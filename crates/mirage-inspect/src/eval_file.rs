//! The `.eval` format: a zip of JSON members, zstd-compressed.
//!
//! | member | holds | written |
//! |---|---|---|
//! | `_journal/start.json` | `{version, eval, plan}` | when the log is created |
//! | `samples/<id>_epoch_<n>.json` | one [`EvalSample`] | as each sample finishes |
//! | `_journal/summaries/<k>.json` | the [`EvalSampleSummary`]s of the samples written since the last flush | at each flush |
//! | `summaries.json` | every summary | at the end |
//! | `reductions.json` | [`EvalSampleReductions`] | at the end, when there are any |
//! | `header.json` | the [`EvalLog`] without samples and reductions | at the end |
//!
//! A running log has no `header.json`: readers take the header from `_journal/start.json` and
//! the summaries from the journal. Each flush closes the zip (writing its central directory) and
//! atomically replaces the log file with it, so the file on disk is always a valid zip, as
//! Inspect does it. A whole log written at once ([`write_eval_file`]) is published only when it is
//! complete, so a rewrite that fails leaves the file it would have replaced as it was.
//!
//! Each flush copies the whole archive, so flushing after every sample costs time and disk
//! writes that grow with the square of the sample count. The writer flushes after every sample
//! until the log holds twenty, then whenever the samples since the last flush reach a twentieth of
//! the log (`CHECKPOINT_PARTS`), which keeps the copying in proportion to the log's size. A runner
//! that cancels still finishes the log, so only a killed process loses the unflushed samples.
//! `cargo run --release -p mirage-inspect --example checkpoint_bench` measures it.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::json;
use crate::log::{EvalLog, EvalPlan, EvalResults, EvalSampleReductions, EvalSpec, EvalStats, EvalStatus};
use crate::sample::{EvalError, EvalSample, EvalSampleSummary, SampleId};
use crate::{Error, Result};

const HEADER_JSON: &str = "header.json";
const START_JSON: &str = "_journal/start.json";
const SUMMARIES_JSON: &str = "summaries.json";
const REDUCTIONS_JSON: &str = "reductions.json";
const JOURNAL_SUMMARIES: &str = "_journal/summaries/";
const JOURNAL_CONFIG_UPDATES: &str = "_journal/config_updates/";

/// Inspect's zstd level (zstandard's default).
const ZSTD_LEVEL: i64 = 3;

/// A running log on disk is at most `1 / CHECKPOINT_PARTS` of its samples behind the writer: a
/// flush waits until the samples since the last one are that fraction of the log, so up to this
/// many samples every one is flushed as it finishes.
const CHECKPOINT_PARTS: usize = 20;

pub fn sample_member(id: &SampleId, epoch: u32) -> String {
    format!("samples/{id}_epoch_{epoch}.json")
}

/// `_journal/start.json`: what a running log knows before any sample finishes.
#[derive(Serialize, Deserialize)]
struct LogStart {
    version: u32,
    eval: EvalSpec,
    plan: EvalPlan,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SampleKey {
    /// The sample id (typed from the summaries; an id they don't list is taken as a string).
    pub id: SampleId,
    pub epoch: u32,
    member: String,
}

impl SampleKey {
    fn parse(member: &str) -> Option<Self> {
        let rest = member.strip_prefix("samples/")?.strip_suffix(".json")?;
        let (id, epoch) = rest.rsplit_once("_epoch_")?;
        Some(Self { id: SampleId::Str(id.to_string()), epoch: epoch.parse().ok()?, member: member.to_string() })
    }

    pub fn member(&self) -> &str {
        &self.member
    }
}

/// Reads a `.eval` log member by member, so samples load one at a time.
pub struct EvalLogReader<R: Read + Seek = BufReader<File>> {
    archive: ZipArchive<R>,
    names: Vec<String>,
}

impl EvalLogReader<BufReader<File>> {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let file = open_shared(path).map_err(|e| Error::io(path, e))?;
        Self::new(BufReader::new(file))
    }
}

/// Opens a log to read. On Windows a file open without `FILE_SHARE_DELETE` can't be replaced, so
/// a reader of a running log (the Runs screen, `mirage report`) would stop its writer's next
/// snapshot; this one lets the writer replace the file under it, as Unix always does.
fn open_shared(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_SHARE_WRITE: u32 = 2;
        const FILE_SHARE_DELETE: u32 = 4;
        std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).open(path)
    }
    #[cfg(not(windows))]
    File::open(path)
}

impl<R: Read + Seek> EvalLogReader<R> {
    pub fn new(reader: R) -> Result<Self> {
        let archive = ZipArchive::new(reader)?;
        let mut seen = HashSet::new();
        let names = archive.file_names().filter_map(|n| n.ok()).map(|n| n.to_string()).filter(|n| seen.insert(n.clone())).collect();
        Ok(Self { archive, names })
    }

    /// Every member name, in the order the zip lists them.
    pub fn member_names(&self) -> &[String] {
        &self.names
    }

    pub fn has_member(&self, name: &str) -> bool {
        self.names.iter().any(|n| n == name)
    }

    pub fn member_bytes(&mut self, name: &str) -> Result<Vec<u8>> {
        let mut entry = match self.archive.by_name(name) {
            Ok(entry) => entry,
            Err(zip::result::ZipError::FileNotFound) => return Err(Error::MissingMember(name.into())),
            Err(e) => return Err(e.into()),
        };
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut bytes).map_err(|e| Error::Member { member: name.into(), source: Box::new(e) })?;
        Ok(bytes)
    }

    /// A member parsed as JSON (Inspect's `NaN` and `Infinity` tokens accepted).
    pub fn member<T: DeserializeOwned>(&mut self, name: &str) -> Result<T> {
        let bytes = self.member_bytes(name)?;
        json::from_slice(&bytes).map_err(|e| Error::Member { member: name.into(), source: Box::new(e) })
    }

    /// Whether the eval finished writing its log (it has `header.json`).
    pub fn is_finished(&self) -> bool {
        self.has_member(HEADER_JSON)
    }

    /// The header: `header.json`, or for a running log a `started` header from the journal.
    pub fn header(&mut self) -> Result<EvalLog> {
        if self.is_finished() {
            return self.member(HEADER_JSON);
        }
        if !self.has_member(START_JSON) {
            return Err(Error::NotALog);
        }
        let start: LogStart = self.member(START_JSON)?;
        let mut log = EvalLog::new(start.eval, start.plan);
        log.version = start.version;
        let updates = self.journal(JOURNAL_CONFIG_UPDATES);
        if !updates.is_empty() {
            let updates = updates.iter().map(|name| self.member::<serde_json::Value>(name)).collect::<Result<Vec<_>>>()?;
            log.extra.insert("config_updates".into(), updates.into());
        }
        Ok(log)
    }

    /// Every sample summary: `summaries.json`, or for a running log the journal's. A sample
    /// recorded twice keeps its last summary.
    pub fn summaries(&mut self) -> Result<Vec<EvalSampleSummary>> {
        let batches: Vec<Vec<EvalSampleSummary>> =
            if self.has_member(SUMMARIES_JSON) { vec![self.member(SUMMARIES_JSON)?] } else { self.journal(JOURNAL_SUMMARIES).iter().map(|name| self.member(name)).collect::<Result<_>>()? };
        let mut by_key: IndexMap<(String, u32), EvalSampleSummary> = IndexMap::new();
        for summary in batches.into_iter().flatten() {
            by_key.insert((summary.id.to_string(), summary.epoch), summary);
        }
        Ok(by_key.into_values().collect())
    }

    pub fn reductions(&mut self) -> Result<Option<Vec<EvalSampleReductions>>> {
        if self.has_member(REDUCTIONS_JSON) { self.member(REDUCTIONS_JSON).map(Some) } else { Ok(None) }
    }

    /// The samples in the log, in Inspect's order: by epoch, then id. Member names don't say
    /// whether an id is an int, so the summaries decide (Inspect pads int ids to sort them).
    pub fn sample_keys(&mut self) -> Vec<SampleKey> {
        let typed: HashMap<(String, u32), SampleId> = self.summaries().unwrap_or_default().into_iter().map(|s| ((s.id.to_string(), s.epoch), s.id)).collect();
        let mut keys: Vec<SampleKey> = self.names.iter().filter_map(|n| SampleKey::parse(n)).collect();
        for key in &mut keys {
            if let Some(id) = typed.get(&(key.id.to_string(), key.epoch)) {
                key.id = id.clone();
            }
        }
        keys.sort_by_cached_key(|k| (k.epoch, k.id.sort_key()));
        keys
    }

    pub fn sample(&mut self, id: &SampleId, epoch: u32) -> Result<EvalSample> {
        self.member(&sample_member(id, epoch))
    }

    /// The samples one at a time, in Inspect's order.
    pub fn samples(&mut self) -> Samples<'_, R> {
        let keys = self.sample_keys().into_iter();
        Samples { reader: self, keys }
    }

    /// The whole log, or just its header (with reductions, as Inspect reads it).
    pub fn read(&mut self, header_only: bool) -> Result<EvalLog> {
        let mut log = self.header()?;
        if log.results.is_some() {
            log.reductions = self.reductions()?;
        }
        if !header_only {
            let mut samples: Vec<EvalSample> = self.samples().collect::<Result<_>>()?;
            samples.sort_by_cached_key(|s| (s.epoch, s.id.sort_key()));
            log.samples = Some(samples);
        }
        Ok(log)
    }

    /// Journal members under `dir`, in write order.
    fn journal(&self, dir: &str) -> Vec<String> {
        let mut entries: Vec<(u64, String)> = self.names.iter().filter_map(|n| n.strip_prefix(dir)?.strip_suffix(".json")?.parse().ok().map(|i| (i, n.clone()))).collect();
        entries.sort();
        entries.into_iter().map(|(_, n)| n).collect()
    }
}

/// Iterator over a log's samples; each is read and parsed when it is reached.
pub struct Samples<'a, R: Read + Seek> {
    reader: &'a mut EvalLogReader<R>,
    keys: std::vec::IntoIter<SampleKey>,
}

impl<R: Read + Seek> Iterator for Samples<'_, R> {
    type Item = Result<EvalSample>;

    fn next(&mut self) -> Option<Self::Item> {
        let key = self.keys.next()?;
        Some(self.reader.member(key.member()))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.keys.size_hint()
    }
}

#[derive(Debug, Clone)]
pub struct LogFinish {
    pub status: EvalStatus,
    pub stats: EvalStats,
    pub results: Option<EvalResults>,
    pub error: Option<EvalError>,
    pub reductions: Option<Vec<EvalSampleReductions>>,
}

/// Writes a `.eval` log while the eval runs: samples as they finish, then the results.
///
/// The log file exists from [`create`](Self::create) on and is a readable `started` log after
/// every flush; [`finish`](Self::finish) makes it final. Samples are flushed as they finish until
/// the log holds twenty, then in batches of a twentieth of the log (see the module docs).
/// Dropping the writer without finishing leaves the last flushed state, like an interrupted
/// Inspect run. The writer is synchronous; a concurrent runner shares it behind a mutex.
pub struct EvalLogWriter {
    path: PathBuf,
    zip: Option<ZipWriter<File>>,
    start: LogStart,
    summaries: IndexMap<(String, u32), EvalSampleSummary>,
    pending: Vec<EvalSampleSummary>,
    journal_count: u32,
    flush_every: usize,
    /// Whether flushes replace the file on disk. A whole log written at once is staged and
    /// published only by `finish`.
    live: bool,
}

impl EvalLogWriter {
    /// Start a log at `path` (Inspect names it with [`EvalSpec::log_file_name`]), creating its
    /// directory, and write `_journal/start.json`, so the file is a readable `started` log at once.
    pub fn create(path: impl Into<PathBuf>, eval: EvalSpec, plan: EvalPlan) -> Result<Self> {
        Self::start(path.into(), LogStart { version: crate::LOG_SCHEMA_VERSION, eval, plan }, true)
    }

    fn start(path: PathBuf, start: LogStart, live: bool) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| Error::io(dir, e))?;
        }
        let temp = tempfile::tempfile().map_err(|e| Error::io(&path, e))?;
        let mut writer = Self { path, zip: Some(ZipWriter::new(temp)), start, summaries: IndexMap::new(), pending: Vec::new(), journal_count: 0, flush_every: 1, live };
        let start = json::to_vec(&writer.start).map_err(|e| Error::Member { member: START_JSON.into(), source: Box::new(e) })?;
        writer.put(START_JSON, &start)?;
        if live {
            writer.snapshot(false)?;
        }
        Ok(writer)
    }

    /// Flush to disk after at least every `n` samples instead of every one (Inspect's
    /// `log_buffer`). A log past twenty samples may wait longer, as above.
    pub fn flush_every(mut self, n: usize) -> Self {
        self.flush_every = n.max(1);
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn summaries(&self) -> impl Iterator<Item = &EvalSampleSummary> {
        self.summaries.values()
    }

    /// Add a finished sample. Each `(id, epoch)` can be written once.
    pub fn write_sample(&mut self, sample: &EvalSample) -> Result<()> {
        let key = (sample.id.to_string(), sample.epoch);
        if self.summaries.contains_key(&key) {
            return Err(Error::DuplicateSample { id: key.0, epoch: key.1 });
        }
        let member = sample_member(&sample.id, sample.epoch);
        let bytes = json::to_vec(sample).map_err(|e| Error::Member { member: member.clone(), source: Box::new(e) })?;
        self.put(&member, &bytes)?;
        let summary = sample.summary();
        self.summaries.insert(key, summary.clone());
        self.pending.push(summary);
        if self.pending.len() >= self.flush_every && self.pending.len() * CHECKPOINT_PARTS >= self.summaries.len() {
            self.flush()?;
        }
        Ok(())
    }

    /// Journal the pending summaries and replace the file on disk with the current state (a
    /// staged whole log is only journalled; `finish` publishes it).
    pub fn flush(&mut self) -> Result<()> {
        self.journal_pending()?;
        if self.live { self.snapshot(false) } else { Ok(()) }
    }

    /// Write the summaries, reductions and header, and close the log.
    pub fn finish(self, finish: LogFinish) -> Result<EvalLog> {
        let mut header = EvalLog::new(self.start.eval.clone(), self.start.plan.clone());
        header.version = self.start.version;
        header.status = finish.status;
        header.total_samples = Some(finish.results.as_ref().map_or(self.summaries.len() as u64, |r| r.total_samples));
        header.results = finish.results;
        header.stats = finish.stats;
        header.error = finish.error;
        self.finish_with_header(header, finish.reductions)
    }

    /// Finish with a header given whole (samples and reductions in it are ignored).
    pub(crate) fn finish_with_header(mut self, mut header: EvalLog, reductions: Option<Vec<EvalSampleReductions>>) -> Result<EvalLog> {
        header.samples = None;
        header.reductions = None;
        self.journal_pending()?;
        let summaries: Vec<EvalSampleSummary> = self.summaries.values().cloned().collect();
        self.put_json(SUMMARIES_JSON, &summaries)?;
        if let Some(reductions) = &reductions {
            self.put_json(REDUCTIONS_JSON, reductions)?;
        }
        self.put_json(HEADER_JSON, &header)?;
        self.snapshot(true)?;
        if let Some(zip) = self.zip.take() {
            zip.finish()?;
        }
        header.reductions = reductions.filter(|_| header.results.is_some());
        Ok(header)
    }

    fn journal_pending(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        self.journal_count += 1;
        let name = format!("{JOURNAL_SUMMARIES}{}.json", self.journal_count);
        let pending = std::mem::take(&mut self.pending);
        self.put_json(&name, &pending)
    }

    fn put_json<T: Serialize + ?Sized>(&mut self, name: &str, value: &T) -> Result<()> {
        let bytes = json::to_vec(value).map_err(|e| Error::Member { member: name.into(), source: Box::new(e) })?;
        self.put(name, &bytes)
    }

    fn put(&mut self, name: &str, bytes: &[u8]) -> Result<()> {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Zstd).compression_level(Some(ZSTD_LEVEL));
        let zip = self.zip.as_mut().expect("zip is open until finish");
        zip.start_file(name, options)?;
        io::Write::write_all(zip, bytes).map_err(|e| Error::io(&self.path, e))?;
        Ok(())
    }

    /// Close the zip, copy it over the log file atomically, and reopen it for appending.
    fn snapshot(&mut self, fsync: bool) -> Result<()> {
        let mut file = self.zip.take().expect("zip is open until finish").finish()?;
        let copied = self.copy_out(&mut file, fsync);
        self.zip = Some(ZipWriter::new_append(file)?);
        copied
    }

    fn copy_out(&self, file: &mut File, fsync: bool) -> Result<()> {
        let io_err = |e| Error::io(&self.path, e);
        file.seek(SeekFrom::Start(0)).map_err(io_err)?;
        let dir = match self.path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let mut builder = tempfile::Builder::new();
        builder.prefix(".mirage-log-").suffix(".tmp");
        #[cfg(unix)]
        builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
        let mut out = builder.tempfile_in(dir).map_err(io_err)?;
        io::copy(file, &mut out).map_err(io_err)?;
        if fsync {
            out.as_file().sync_all().map_err(io_err)?;
        }
        // `std::fs::rename`, not `persist`: on Windows it renames with POSIX semantics, which replace
        // a log a reader holds open with delete sharing (ours does), where `persist`'s MoveFileEx
        // refuses any open log. Another program's reader (Inspect View) may not share delete; its
        // reads are brief, so wait them out for up to two seconds.
        let (file, temp) = out.keep().map_err(|e| io_err(e.error))?;
        drop(file);
        let mut tries = 0;
        loop {
            match std::fs::rename(&temp, &self.path) {
                Ok(()) => return Ok(()),
                Err(e) if cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied && tries < 40 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&temp);
                    return Err(io_err(e));
                }
            }
        }
    }
}

/// Write a whole log as `.eval`. It is built in a temporary file and replaces `path` only once
/// it is complete: a log that fails to write (a duplicate sample, a full disk) leaves the file
/// at `path` as it was.
pub fn write_eval_file(path: impl Into<PathBuf>, log: &EvalLog) -> Result<()> {
    let samples = log.samples.as_deref().unwrap_or_default();
    let start = LogStart { version: log.version, eval: log.eval.clone(), plan: log.plan.clone() };
    let mut writer = EvalLogWriter::start(path.into(), start, false)?.flush_every(samples.len().max(1));
    for sample in samples {
        writer.write_sample(sample)?;
    }
    writer.finish_with_header(log.clone(), log.reductions.clone())?;
    Ok(())
}
