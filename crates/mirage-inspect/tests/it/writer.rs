//! The streaming writer: the log on disk is readable while samples arrive, and final after finish.

use crate::common;

use common::build;
use mirage_inspect::{Error, EvalLogReader, EvalLogWriter, EvalStatus, SampleId, read_eval_log, unflushed_path, write_eval_log};

#[test]
fn a_running_log_is_readable_after_each_flush_and_final_after_finish() {
    let dir = tempfile::tempdir().unwrap();
    let eval = build::spec();
    let path = dir.path().join("logs").join(eval.log_file_name());
    let mut writer = EvalLogWriter::create(&path, eval.clone(), build::plan()).unwrap();

    let started = read_eval_log(&path, false).unwrap();
    assert_eq!(started.status, EvalStatus::Started);
    assert_eq!(started.eval, eval);
    assert_eq!(started.samples.unwrap().len(), 0);

    let samples = build::samples();
    writer.write_sample(&samples[0]).unwrap();
    let mut reader = EvalLogReader::open(&path).unwrap();
    assert!(!reader.is_finished());
    assert_eq!(reader.summaries().unwrap().len(), 1, "the journal holds the first summary");
    assert_eq!(reader.sample(&samples[0].id, 1).unwrap(), samples[0]);

    assert!(matches!(writer.write_sample(&samples[0]), Err(Error::DuplicateSample { .. })));
    for sample in &samples[1..] {
        writer.write_sample(sample).unwrap();
    }
    let header = writer.finish(build::finish()).unwrap();
    assert_eq!(header.status, EvalStatus::Success);
    assert!(header.reductions.is_some());

    let log = read_eval_log(&path, false).unwrap();
    assert_eq!(log.status, EvalStatus::Success);
    assert_eq!(log.total_samples, Some(6));
    assert!(log.results.as_ref().unwrap().scores[1].metrics["stderr"].value.is_nan());
    let read: Vec<_> = log.samples.unwrap();
    assert_eq!(read.len(), samples.len());
    for sample in &samples {
        assert!(read.contains(sample), "{} epoch {} changed on disk", sample.id, sample.epoch);
    }
    let mut reader = EvalLogReader::open(&path).unwrap();
    assert!(reader.is_finished());
    let summaries = reader.summaries().unwrap();
    assert_eq!(summaries.len(), 6);
    assert!(summaries.iter().filter(|s| s.id == SampleId::from("broken")).all(|s| s.error.is_some()));
    let names = reader.member_names();
    for member in ["_journal/start.json", "_journal/summaries/1.json", "_journal/summaries/6.json", "summaries.json", "reductions.json", "header.json", "samples/tampered_epoch_2.json"] {
        assert!(names.iter().any(|n| n == member), "no {member}");
    }
    assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1, "no temp files left beside the log");
}

#[test]
fn flushes_can_be_batched_and_a_sample_that_waits_on_one_is_kept_beside_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("batched.eval");
    let beside = unflushed_path(&path);
    // The zip as Inspect reads it, without the file beside it.
    let zipped = || EvalLogReader::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap())).unwrap().sample_keys().len();
    let mut writer = EvalLogWriter::create(&path, build::spec(), build::plan()).unwrap().flush_every(2);
    let samples = build::samples();
    writer.write_sample(&samples[0]).unwrap();
    assert_eq!(zipped(), 0, "not flushed yet");
    let mut reader = EvalLogReader::open(&path).unwrap();
    assert_eq!((reader.sample_keys().len(), reader.summaries().unwrap().len()), (1, 1));
    assert_eq!(reader.sample(&samples[0].id, samples[0].epoch).unwrap(), samples[0]);

    writer.write_sample(&samples[1]).unwrap();
    assert_eq!((zipped(), std::fs::metadata(&beside).unwrap().len()), (2, 0), "a flush empties the file");
    writer.write_sample(&samples[2]).unwrap();
    drop(writer);
    assert_eq!(zipped(), 2);
    let log = read_eval_log(&path, false).unwrap();
    assert_eq!(log.status, EvalStatus::Started);
    assert_eq!(
        log.samples.unwrap(),
        {
            let mut all = samples[..3].to_vec();
            all.sort_by_key(|s| (s.epoch, s.id.to_string()));
            all
        },
        "an interrupted run keeps every sample that finished"
    );

    // A writer killed between its flush and emptying the file, one whose write was cut short and that wrote on,
    // and one killed while it wrote a line.
    let kept = std::fs::read(&beside).unwrap();
    let flushed = serde_json::to_vec(&samples[0]).unwrap();
    std::fs::write(&beside, [flushed.as_slice(), b"\n", &kept[..kept.len() / 2], kept.as_slice(), &kept[..kept.len() / 2]].concat()).unwrap();
    let mut reader = EvalLogReader::open(&path).unwrap();
    assert_eq!((reader.sample_keys().len(), reader.summaries().unwrap().len()), (3, 3));
    #[cfg(unix)]
    {
        let link = dir.path().join("link.eval");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert_eq!(EvalLogReader::open(&link).unwrap().sample_keys().len(), 3, "the file is beside the log itself");
    }

    // A log written whole at the same path has every sample in it, and the file goes.
    let mut whole = read_eval_log(&path, false).unwrap();
    whole.status = EvalStatus::Cancelled;
    write_eval_log(&path, &whole).unwrap();
    assert!(!beside.exists());
    assert_eq!(read_eval_log(&path, false).unwrap().samples.unwrap().len(), 3);
}

#[test]
fn samples_read_back_in_inspects_order_with_typed_ids() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("order.eval");
    let mut writer = EvalLogWriter::create(&path, build::spec(), build::plan()).unwrap();
    let ids: Vec<SampleId> = vec!["9".into(), "b".into(), "10".into(), SampleId::Int(3), SampleId::Int(-10), SampleId::Int(-5)];
    for id in &ids {
        writer.write_sample(&mirage_inspect::EvalSample { id: id.clone(), epoch: 1, ..build::broken(1) }).unwrap();
    }
    drop(writer);
    // inspect_ai's read_eval_log gives [-5, -10, 3, '10', '9', 'b'] for these ids
    let want = vec![SampleId::Int(-5), SampleId::Int(-10), SampleId::Int(3), "10".into(), "9".into(), "b".into()];
    let read: Vec<SampleId> = read_eval_log(&path, false).unwrap().samples.unwrap().into_iter().map(|s| s.id).collect();
    assert_eq!(read, want);
    let mut reader = EvalLogReader::open(&path).unwrap();
    let lazily: Vec<SampleId> = reader.samples().map(|s| s.unwrap().id).collect();
    assert_eq!(lazily, want);
}

#[test]
fn a_failed_whole_log_rewrite_leaves_the_old_file_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("whole.eval");
    let mut writer = EvalLogWriter::create(&path, build::spec(), build::plan()).unwrap();
    for sample in &build::samples() {
        writer.write_sample(sample).unwrap();
    }
    writer.finish(build::finish()).unwrap();
    let before = std::fs::read(&path).unwrap();

    let mut log = read_eval_log(&path, false).unwrap();
    let samples = log.samples.as_mut().unwrap();
    samples.push(samples[0].clone());
    assert!(matches!(write_eval_log(&path, &log), Err(Error::DuplicateSample { .. })));

    assert!(std::fs::read(&path).unwrap() == before, "the good log is untouched");
    assert_eq!(read_eval_log(&path, true).unwrap().status, EvalStatus::Success);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temp files left beside the log");
}

#[test]
fn a_long_log_is_flushed_in_proportion_to_its_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.eval");
    let mut writer = EvalLogWriter::create(&path, build::spec(), build::plan()).unwrap();
    // The zip alone, as Inspect reads it: a mirage reader adds the samples kept beside it.
    let on_disk = || EvalLogReader::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap())).unwrap().sample_keys().len();
    let mut flushes = 0;
    let mut last = 0;
    for n in 1..=100usize {
        writer.write_sample(&mirage_inspect::EvalSample { id: SampleId::Int(n as i64), ..build::broken(1) }).unwrap();
        let flushed = on_disk();
        if n <= 20 {
            assert_eq!(flushed, n, "every sample of a short log is flushed as it finishes");
        } else {
            assert!(flushed * 20 >= n * 19, "{flushed} of {n} on disk: more than a twentieth behind");
        }
        flushes += usize::from(flushed != last);
        last = flushed;
        assert_eq!(EvalLogReader::open(&path).unwrap().sample_keys().len(), n, "and none is ever missing to a reader");
    }
    assert!(flushes < 60, "{flushes} flushes for 100 samples");
    writer.finish(build::finish()).unwrap();
    assert_eq!(read_eval_log(&path, false).unwrap().samples.unwrap().len(), 100, "finish writes the rest");
}
