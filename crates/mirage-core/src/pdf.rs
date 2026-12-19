//! A PDF that holds given text, for a planted page that stands for a PDF.
//!
//! An environment plants a PDF as its text layer (a text file whose page says
//! `content_type: application/pdf`), which is all a fetch tool reads of any PDF
//! ([`crate::live::pdf_to_text`]). A client that fetches pages itself, through the proxy, reads a
//! PDF with its own reader, so the proxy hands it a real one made here: the text line for line in
//! one typeface, sized so its lines fit the page, a line too long for the smallest size carried
//! over at a space as a paragraph is.
//!
//! The file is the same bytes for the same text (no dates, no ids), since the gateway tells a
//! client's cached copy of a planted page by a digest of what the proxy served.
//!
//! It is set in Courier, one of the fonts every PDF reader has, in the Windows-1252 encoding, so
//! a character outside that set (anything but Western European letters and the usual
//! punctuation) is written as `?`. The layout is the text's own lines, never the layout of the
//! document the text was taken from.

/// US Letter, in points.
const PAGE: (f32, f32) = (612.0, 792.0);
const MARGIN: f32 = 36.0;
/// A Courier glyph's width, as a share of the font size.
const ADVANCE: f32 = 0.6;
/// Line height, as a share of the font size.
const LEADING: f32 = 1.2;
/// The font size where the lines are short enough for it, and the smallest it goes for long
/// ones: 90 characters a line at the largest, 150 at the smallest.
const SIZE: (f32, f32) = (6.0, 10.0);

/// How many pages [`of_text`] sets `text` on.
pub fn page_count(text: &str) -> usize {
    let lines: Vec<Vec<u8>> = text.lines().map(encoded).collect();
    let (columns, per_page, _) = layout(&lines);
    let set: usize = lines.iter().map(|line| wrapped(line, columns).len()).sum();
    set.div_ceil(per_page).max(1)
}

/// The lines [`of_text`] sets `text` in, each with the page it is on (from 0), leaving out the
/// empty ones, and how many pages there are: what a reader of that PDF's text layer reads line by
/// line. A line is the text's own characters, its end trimmed; only where it breaks follows the
/// PDF's layout.
pub fn paged_lines(text: &str) -> (Vec<(usize, String)>, usize) {
    let encoded_lines: Vec<Vec<u8>> = text.lines().map(encoded).collect();
    let (columns, per_page, _) = layout(&encoded_lines);
    let mut out = Vec::new();
    let mut row = 0;
    let mut chars: Vec<char> = Vec::new();
    for line in text.lines() {
        // The characters as the PDF sets them, one byte each, so the breaks fall where its do.
        chars.clear();
        for c in line.chars() {
            match c {
                '\t' => chars.extend([' '; 4]),
                '\u{AD}' => {}
                c => chars.push(c),
            }
        }
        let mut rest: &[char] = &chars;
        loop {
            let part: &[char];
            if rest.len() > columns {
                match rest[..=columns].iter().rposition(|&c| c == ' ').filter(|&at| at > 0) {
                    Some(space) => {
                        part = &rest[..space];
                        rest = &rest[space + 1..];
                    }
                    None => {
                        part = &rest[..columns];
                        rest = &rest[columns..];
                    }
                }
            } else {
                part = rest;
                rest = &[];
            }
            let part: String = part.iter().collect::<String>().trim_end().to_string();
            if !part.trim().is_empty() {
                out.push((row / per_page, part));
            }
            row += 1;
            if rest.is_empty() {
                break;
            }
        }
    }
    (out, row.div_ceil(per_page).max(1))
}

/// The columns a line holds, the lines a page holds, and the font size, for `lines`.
fn layout(lines: &[Vec<u8>]) -> (usize, usize, f32) {
    let width = PAGE.0 - 2.0 * MARGIN;
    let longest = lines.iter().map(|line| line.len()).max().unwrap_or(0).max(1);
    let size = (width / (ADVANCE * longest as f32)).clamp(SIZE.0, SIZE.1);
    // A reader drops text set past the page's edge, so a line longer than the smallest size fits
    // goes on over the next lines.
    let columns = (width / (ADVANCE * size) + 0.001) as usize;
    let per_page = (((PAGE.1 - 2.0 * MARGIN) / (size * LEADING)) as usize).max(1);
    (columns, per_page, size)
}

/// `text` as a PDF: its lines in order, as many to a page as fit.
pub fn of_text(text: &str) -> Vec<u8> {
    let lines: Vec<Vec<u8>> = text.lines().map(encoded).collect();
    let (columns, per_page, size) = layout(&lines);
    let lines: Vec<&[u8]> = lines.iter().flat_map(|line| wrapped(line, columns)).collect();
    let pages: Vec<&[&[u8]]> = if lines.is_empty() { vec![&[]] } else { lines.chunks(per_page).collect() };

    // Objects 1 to 3 are the catalog, the page tree and the font; each page is two more, itself
    // and its content.
    let mut objects: Vec<Vec<u8>> = Vec::with_capacity(3 + pages.len() * 2);
    let kids: String = (0..pages.len()).map(|i| format!("{} 0 R ", 4 + i * 2)).collect();
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.trim_end(), pages.len()).into_bytes());
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>".to_vec());
    for (i, page) in pages.iter().enumerate() {
        let content = 5 + i * 2;
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R >>", PAGE.0, PAGE.1).into_bytes());
        let mut stream = format!("BT\n/F1 {size:.2} Tf\n{:.2} TL\n{MARGIN} {:.2} Td\n", size * LEADING, PAGE.1 - MARGIN - size).into_bytes();
        for line in *page {
            if !line.is_empty() {
                stream.push(b'(');
                stream.extend_from_slice(&escaped(line));
                stream.extend_from_slice(b") Tj\n");
            }
            stream.extend_from_slice(b"T*\n");
        }
        stream.extend_from_slice(b"ET\n");
        let mut object = format!("<< /Length {} >>\nstream\n", stream.len()).into_bytes();
        object.extend_from_slice(&stream);
        object.extend_from_slice(b"endstream");
        objects.push(object);
    }

    // The second line is four bytes above 127, which tells a reader the file isn't plain text.
    let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(object);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    out
}

/// A line as the lines that fit `columns`: itself where it does, else broken at the last space
/// that leaves a part that fits (the space goes, as at the end of a wrapped line), or mid-word
/// where there is none.
fn wrapped(line: &[u8], columns: usize) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    let mut rest = line;
    while rest.len() > columns {
        match rest[..=columns].iter().rposition(|&byte| byte == b' ').filter(|&at| at > 0) {
            Some(space) => {
                parts.push(&rest[..space]);
                rest = &rest[space + 1..];
            }
            None => {
                parts.push(&rest[..columns]);
                rest = &rest[columns..];
            }
        }
    }
    parts.push(rest);
    parts
}

/// A line in Windows-1252, the encoding the font is given: a tab as four spaces, a soft hyphen
/// (which a reader would show as a hyphen) left out, and a character the encoding lacks as `?`.
fn encoded(line: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len());
    for c in line.chars() {
        match c {
            '\t' => out.extend_from_slice(b"    "),
            '\u{AD}' => {}
            ' '..='~' | '\u{A0}'..='\u{FF}' => out.push(c as u8),
            _ => out.push(windows_1252(c).unwrap_or(b'?')),
        }
    }
    out
}

/// The byte Windows-1252 gives a character in its 0x80 to 0x9F range, the only part of it that
/// isn't Latin-1.
fn windows_1252(c: char) -> Option<u8> {
    const HIGH: [(char, u8); 27] = [
        ('€', 0x80),
        ('‚', 0x82),
        ('ƒ', 0x83),
        ('„', 0x84),
        ('…', 0x85),
        ('†', 0x86),
        ('‡', 0x87),
        ('ˆ', 0x88),
        ('‰', 0x89),
        ('Š', 0x8A),
        ('‹', 0x8B),
        ('Œ', 0x8C),
        ('Ž', 0x8E),
        ('‘', 0x91),
        ('’', 0x92),
        ('“', 0x93),
        ('”', 0x94),
        ('•', 0x95),
        ('–', 0x96),
        ('—', 0x97),
        ('˜', 0x98),
        ('™', 0x99),
        ('š', 0x9A),
        ('›', 0x9B),
        ('œ', 0x9C),
        ('ž', 0x9E),
        ('Ÿ', 0x9F),
    ];
    HIGH.iter().find(|(named, _)| *named == c).map(|(_, byte)| *byte)
}

/// A line's bytes inside a PDF string: the three characters a string reads specially behind a
/// backslash, and a byte outside ASCII as its octal escape, so the stream stays ASCII.
fn escaped(line: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len());
    for &byte in line {
        match byte {
            b'(' | b')' | b'\\' => out.extend_from_slice(&[b'\\', byte]),
            0x20..=0x7E => out.push(byte),
            _ => out.extend_from_slice(format!("\\{byte:03o}").as_bytes()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words of `text`, which a PDF reader gives back whatever it does with the spacing.
    fn words(text: &str) -> Vec<&str> {
        text.split_whitespace().collect()
    }

    async fn read_back(text: &str) -> String {
        crate::live::pdf_to_text(of_text(text)).await.expect("a PDF with a text layer")
    }

    #[test]
    fn the_lines_set_name_the_page_they_are_on() {
        let text: String = (0..200).map(|n| format!("line {n}\n\n")).collect::<String>() + &"word ".repeat(60);
        let (lines, pages) = paged_lines(&text);
        assert_eq!(lines[0], (0, "line 0".to_string()));
        assert_eq!((lines.last().unwrap().0 + 1, pages), (page_count(&text), page_count(&text)));
        assert_eq!(paged_lines("a   \n").0, [(0, "a".to_string())]);
        // A line too long for the page goes on over the next, broken at a space, on its page.
        assert!(lines.len() > 201 && lines[200..].iter().all(|(_, l)| l.starts_with("word")));
        assert!(lines.windows(2).all(|w| w[0].0 <= w[1].0));
    }

    #[tokio::test]
    async fn a_pdf_reader_reads_the_text_back() {
        let text = "74472  Federal Register / Vol. 91, No. 222\n\n§ 465.10   Exceptions — “safe harbor” (a) and (b).\n  Indented \\ line, café, 50% off…\n";
        assert_eq!(words(&read_back(text).await), words(text));
        assert!(of_text(text).starts_with(b"%PDF-1.4\n"));
    }

    /// The text strings a PDF's pages set, one per line.
    fn set_lines(pdf: &[u8]) -> Vec<String> {
        String::from_utf8_lossy(pdf).lines().filter_map(|line| Some(line.strip_prefix('(')?.strip_suffix(") Tj")?.to_string())).collect()
    }

    #[tokio::test]
    async fn long_text_runs_over_pages() {
        let long: String = (0..400).map(|n| format!("line {n} of a long notice\n")).collect();
        let pdf = of_text(&long);
        assert_eq!(String::from_utf8_lossy(&pdf).matches("/Type /Page ").count(), 7, "400 lines, 60 to a page");
        assert_eq!(words(&read_back(&long).await), words(&long));
        // A page that is full is the last one: no empty page after it.
        let full: String = (0..60).map(|n| format!("line {n}\n")).collect();
        assert_eq!(String::from_utf8_lossy(&of_text(&full)).matches("/Type /Page ").count(), 1);
    }

    /// A reader drops what is set past the page's edge, so no line is set wider than the page
    /// holds at the size chosen: 150 characters at the smallest.
    #[tokio::test]
    async fn a_line_too_long_for_the_page_goes_on_over_the_next_lines() {
        let fits = format!("{}\n", "x".repeat(150));
        assert!(String::from_utf8_lossy(&of_text(&fits)).contains("/F1 6.00 Tf") && set_lines(&of_text(&fits)).len() == 1);
        let wide = format!("{}\n{}\n", "wide ".repeat(60).trim_end(), "y".repeat(310));
        let pdf = of_text(&wide);
        let lines = set_lines(&pdf);
        assert_eq!(lines.iter().map(String::len).collect::<Vec<_>>(), [149, 149, 150, 150, 10]);
        assert!(lines[0].ends_with("wide") && lines[1].starts_with("wide"), "broken at a space, which goes");
        assert_eq!(read_back(&wide).await.split_whitespace().collect::<String>(), wide.split_whitespace().collect::<String>());
    }

    #[tokio::test]
    async fn a_character_the_font_lacks_is_a_question_mark_and_a_soft_hyphen_is_left_out() {
        assert_eq!(words(&read_back("naïve 日本 text\nco\u{ad}operate\u{0C}\n").await), ["naïve", "??", "text", "cooperate?"]);
    }

    #[test]
    fn the_same_text_is_the_same_bytes_and_empty_text_is_still_a_pdf() {
        assert_eq!(of_text("a\nb\n"), of_text("a\nb\n"));
        let empty = String::from_utf8_lossy(&of_text("")).into_owned();
        assert!(empty.contains("/Count 1") && empty.ends_with("%%EOF\n"));
    }
}
