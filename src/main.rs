use std::io::Write;
use std::process::ExitCode;

use k_pdf::{Document, ObjRef, Object, TextExtractor};

const USAGE: &str = "\
k-pdf-cli — the command-line tool of k-pdf, a small, low-memory PDF library

USAGE:
    k-pdf-cli info   <file.pdf>
    k-pdf-cli decrypt <in.pdf> <out.pdf> --password <password>
    k-pdf-cli text   <file.pdf> [--page N]
    k-pdf-cli object <file.pdf> <num> [gen] [--decode]
    k-pdf-cli render <file.pdf> <page> <out.png> [--scale S] [--dark]
    k-pdf-cli reorder <in.pdf> <out.pdf> <pages>
    k-pdf-cli delete  <in.pdf> <out.pdf> <pages>
    k-pdf-cli merge   <out.pdf> <in1.pdf> <in2.pdf>...
    k-pdf-cli form    <file.pdf>
    k-pdf-cli outline <file.pdf>
    k-pdf-cli comments  <file.pdf>
    k-pdf-cli highlight <in.pdf> <out.pdf> <words> [--comment <text>]
    k-pdf-cli note      <in.pdf> <out.pdf> <page> <left> <top> <text>
    k-pdf-cli blocks  <file.pdf> <page>
    k-pdf-cli crop    <in.pdf> <out.pdf> <left> <top> <right> <bottom> [pages]
    k-pdf-cli rotate  <in.pdf> <out.pdf> <degrees> [pages]
    k-pdf-cli watermark <in.pdf> <out.pdf> <text> [--angle -45] [--opacity 0.22] [--size 64] [--color #bf2626] [--tile] [--behind] [--pages 1,3-5]
    k-pdf-cli header-footer <in.pdf> <out.pdf> [--header-left …] [--header-center …] [--header-right …]
                      [--footer-left …] [--footer-center …] [--footer-right …] [--size 9.5] [--start 1] [--skip-first] [--rule] [--pages …]
    k-pdf-cli page-numbers <in.pdf> <out.pdf> [--position bottom-center] [--format \"{page} / {total}\"] [--style arabic|roman|ROMAN|alpha|ALPHA]
                      [--start 1] [--skip-first] [--size 10] [--pages …]
    k-pdf-cli edit    <in.pdf> <out.pdf> <page> <block> <new text>
    k-pdf-cli redact  <in.pdf> <out.pdf> <page> <left> <top> <right> <bottom>
    k-pdf-cli redact  <in.pdf> <out.pdf> --text <words> [pages]
    k-pdf-cli compress <in.pdf> <out.pdf> [--best] [--no-jpeg] [--brotli]
    k-pdf-cli fill    <in.pdf> <out.pdf> <name=value>...
    k-pdf-cli blank   <out.pdf> [letter|a4|<width>x<height>]
    k-pdf-cli add-field <in.pdf> <out.pdf> <text|check|dropdown> <name> <page> <left> <top> <right> <bottom>
                      [--multiline] [--required] [--size PT] [--options a,b,c] [--tooltip <text>]
    k-pdf-cli sign    <in.pdf> <out.pdf> <page> <left> <top> <width> --from <image|pdf>
                      [--source-page N] [--area x0,y0,x1,y1] [--ink original|black|blue]
    k-pdf-cli sign    <in.pdf> <out.pdf> <page> <left> <top> <width> --text <name>
                      [--font <family>] [--ink black|blue]
    k-pdf-cli search  <file.pdf> <words> [--case] [--words] [--no-images]
    k-pdf-cli ocr     <file.pdf> [--page N]
    k-pdf-cli read    <file.pdf> [--mode content|everything] [--page N] [--math deterministic|hybrid-llm] [--llm-model <id>]
    k-pdf-cli speak   <text> <out.wav> [--model supertonic-2|piper-lessac|piper-ryan|piper-cori] [--speaker F1] [--speed 1.0] [--dir <voices>]
    k-pdf-cli scan    <out.pdf> <photo>... [--mode color|gray|bw|original] [--whole]
                      [--no-straighten] [--handwriting] [--corners x1,y1,x2,y2,x3,y3,x4,y4]
    k-pdf-cli images  <out.pdf> <image>...
    k-pdf-cli update  [--check]

    Password-protected PDFs: add --password <password> (the user's or the
    owner's) to any command. Saved copies keep the same password.

COMMANDS:
    info     Show version, page count, metadata and page sizes
    decrypt  Save a copy of a password-protected PDF without its password
    text     Extract plain text (all pages, or one page with --page, 1-based)
    object   Print an object; with --decode, write a stream's decoded data to stdout
    render   Render a page (1-based) to a PNG; scale is pixels per point (default 2);
             --dark renders it as dark mode for reading does
    reorder  Save a copy with pages in a new order, e.g. \"3,1,2\" or \"5-10,1-4\"
             (pages left out are dropped)
    delete   Save a copy without some pages, e.g. \"2\" or \"1,4-6\" (their form fields go too)
    merge    Combine PDFs into one, in the order given
    form     List the form fields with their kinds and values
    outline  List the sections and subsections (bookmarks) with their pages
    comments List the comments: highlights, notes and other markup, with their text
    highlight Highlight every occurrence of some words, optionally with a comment
    note     Add a comment at a spot on a page (1-based; points from its top-left corner)
    fill     Fill in form fields: text as name=text, check boxes as name=on/off,
             radio buttons and choices as name=<option>
    blank    Make a PDF with one blank page (Letter, A4, or a size in points), to
             start a form from
    add-field Add a fillable field to a page (1-based; points from its top-left corner
             as shown): a text box (--multiline for several lines), a check box or a
             drop-down list (--options). --size sets the text size (default: fit
             to the field); --required marks it as needing an answer
    sign     Put a signature on a page (1-based; points from its top-left corner as
             shown; the height follows from the width): the signature is lifted off
             a photo or scan (an image, or a page of a PDF, --source-page, default 1),
             from --area (pixels; a PDF page is 3300 pixels on its longer side) or
             all of it, with the paper made transparent and the ink in one color
             (--ink: as written (default), black or blue). With --text, the name is
             written in a handwriting font instead (--font, default the first one
             installed; `sign --fonts` lists them)
    crop     Keep only the given area of pages (points from the top-left corner of the
             page as shown; all pages, or e.g. \"1,3-5\"); \"crop in out none\" uncrops
    rotate   Turn pages clockwise by 90, 180 or 270 degrees (negative: counterclockwise);
             all pages, or e.g. \"1,3-5\"
    watermark Add a diagonal, tiled, or corner text watermark to pages (--angle,
             --opacity, --size, --color #RRGGBB, --tile, --behind, --pages)
    header-footer Add headers and/or footers with {page}, {total}, {date}, {title}
             placeholders (--header-left/center/right, --footer-left/center/right,
             --size, --start, --skip-first, --rule, --pages)
    page-numbers Add page numbers (--position bottom-center|bottom-right|bottom-left|
             top-center|top-right|top-left|bottom-outside|top-outside, --format,
             --style arabic|roman|ROMAN|alpha|ALPHA, --start, --skip-first, --pages)
    blocks   List the editable text blocks of a page (1-based)
    edit     Replace a text block (numbered as by `blocks`) with new text, keeping
             its font, size and color
    redact   Permanently remove what is in an area of a page (points from its top-left
             corner as shown), or every occurrence of some words (all pages, or e.g.
             \"1,3-5\"): text, image pixels, shapes and annotations there are removed
             and a black box is drawn in their place
    compress Make a smaller copy: duplicates merged, streams recompressed (libdeflate,
             on all cores). Lossless by default; --best tries harder (highest Deflate
             level and lossless MozJPEG optimization; --no-jpeg skips this). --quality
             lossless|high|medium|low (or --dpi N and --jpeg-quality 1-100) shrinks and
             re-encodes photos/raster images for much smaller files while keeping text
             and vectors razor-sharp. --brotli also allows Brotli compression (PDF 2.0
             extension): smaller still, but many PDF readers can't open such files
    search   Find words: each place with its page and the text around it. Case and
             line breaks are ignored (--case matches case; --words whole words
             only). Text in images (scans, photos, figures) is read too, unless
             --no-images, when the text-recognition models are installed
    ocr      Print the text read in the images of each page (or one page)
    read     Plan speech units for Read Aloud (--mode content (default) skips headers,
             footers, page numbers, diagrams and references; --mode everything reads all text)
    voices   Scan this machine's hardware (CPU, RAM, GPU/VRAM) and show Read Aloud voice
             model compatibility, details, and setup; `voices setup <id>` auto-installs a
             managed runtime (chatterbox, orpheus-3b, f5-tts, csm-1b)
    speak    Synthesize text to a WAV file using an installed CPU model (supertonic-2,
             kokoro-82m, piper-*) or auto-managed runtime (chatterbox, orpheus-3b, f5-tts, csm-1b)
    images   Make a PDF from images kept as they are, one page per image (JPEG, PNG,
             GIF, BMP, TIFF or WebP). JPEGs are copied in unchanged
    scan     Make a PDF from photos of pages (JPEG, PNG, GIF, BMP, TIFF or WebP), one
             page per photo, or clean up a scanned PDF (each of its pages, whole
             unless --corners): the page is found in each photo, flattened,
             straightened and cleaned up like a scan (--mode: color (default),
             gray, bw for black and white, or original). --handwriting darkens
             faint ink and pencil and keeps ruled lines light (and out of bw). --whole uses the whole photo; --corners gives the page's
             corners (top left, top right, bottom right, bottom left, in pixels)
             when there is one photo
    update   Check GitHub Releases for a newer version of k-pdf and replace the
             installed k-pdf and k-pdf-cli in place (--check only checks without
             downloading or modifying files)";

/// The password given with `--password`, for protected files.
static PASSWORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Opens a PDF, with the password given with `--password` if it is
/// protected.
fn open_pdf(path: impl AsRef<std::path::Path>) -> k_pdf::Result<Document> {
    Document::open_with_password(path, PASSWORD.get().map_or("", String::as_str))
}

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // `--password` goes with any command.
    if let Some(i) = args.iter().position(|a| a == "--password")
        && i + 1 < args.len()
    {
        let password = args.remove(i + 1);
        args.remove(i);
        PASSWORD.set(password).ok();
    }
    let result = match args.first().map(String::as_str) {
        Some("info") if args.len() == 2 => info(&args[1]),
        Some("decrypt") if args.len() == 3 => decrypt(&args[1], &args[2]),
        Some("text") => text(&args[1..]),
        Some("object") => object(&args[1..]),
        Some("render") => render(&args[1..]),
        Some("reorder") if args.len() == 4 => reorder(&args[1], &args[2], &args[3]),
        Some("delete") if args.len() == 4 => delete(&args[1], &args[2], &args[3]),
        Some("merge") if args.len() >= 3 => merge(&args[1], &args[2..]),
        Some("form") if args.len() == 2 => form(&args[1]),
        Some("outline") if args.len() == 2 => outline(&args[1]),
        Some("comments") if args.len() == 2 => comments(&args[1]),
        Some("highlight") if args.len() == 4 || args.len() == 6 => highlight(&args[1..]),
        Some("note") if args.len() == 7 => note(&args[1..]),
        Some("blocks") if args.len() == 3 => blocks(&args[1], &args[2]),
        Some("crop") if args.len() >= 4 => crop(&args[1..]),
        Some("rotate") if args.len() == 4 || args.len() == 5 => rotate(&args[1..]),
        Some("watermark") if args.len() >= 4 => watermark_cmd(&args[1..]),
        Some("header-footer") if args.len() >= 3 => header_footer_cmd(&args[1..]),
        Some("page-numbers") if args.len() >= 3 => page_numbers_cmd(&args[1..]),
        Some("redact") if args.len() >= 4 => redact(&args[1..]),
        Some("compress") if args.len() >= 3 => compress(&args[1..]),
        Some("edit") if args.len() == 6 => edit(&args[1], &args[2], &args[3], &args[4], &args[5]),
        Some("fill") if args.len() >= 4 => fill(&args[1], &args[2], &args[3..]),
        Some("blank") if args.len() == 2 || args.len() == 3 => blank(&args[1..]),
        Some("add-field") if args.len() >= 10 => add_field(&args[1..]),
        Some("sign") if args.get(1).is_some_and(|a| a == "--fonts") => sign_fonts(),
        Some("sign") if args.len() >= 9 => sign(&args[1..]),
        Some("scan") if args.len() >= 3 => scan(&args[1..]),
        Some("images") if args.len() >= 3 => images(&args[1..]),
        Some("search") if args.len() >= 3 => search(&args[1..]),
        Some("ocr") if args.len() >= 2 => ocr(&args[1..]),
        Some("read") if args.len() >= 2 => read_cmd(&args[1..]),
        Some("voices") => voices_cmd(&args[1..]),
        Some("speak") if args.len() >= 3 => speak_cmd(&args[1..]),
        Some("update") => update_cmd(&args[1..]),
        Some("-V" | "--version") => {
            println!("k-pdf-cli {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

type CliResult = Result<(), Box<dyn std::error::Error>>;

fn reorder(input: &str, output: &str, spec: &str) -> CliResult {
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    let order = parse_page_list(spec, count)?;
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let file = std::fs::File::create(output)?;
    k_pdf::write_with_page_order(&doc, &order, file)?;
    println!("wrote {output} ({} pages)", order.len());
    Ok(())
}

fn delete(input: &str, output: &str, spec: &str) -> CliResult {
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    let gone = parse_page_list(spec, count)?;
    let keep: Vec<usize> = (0..count).filter(|p| !gone.contains(p)).collect();
    if keep.is_empty() {
        return Err("can't delete every page: a PDF needs at least one".into());
    }
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    k_pdf::write_with_page_order(&doc, &keep, std::fs::File::create(output)?)?;
    println!("wrote {output}: deleted {} pages, {} left", gone.len(), keep.len());
    Ok(())
}

fn crop(args: &[String]) -> CliResult {
    let (input, output) = (&args[0], &args[1]);
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    let (rect, rest) = if args[2] == "none" {
        (None, &args[3..])
    } else {
        let n: Vec<f32> = args.get(2..6).ok_or("expected <left> <top> <right> <bottom>")?.iter().map(|v| v.parse::<f32>()).collect::<Result<_, _>>()?;
        (Some([n[0], n[1], n[2], n[3]]), args.get(6..).unwrap_or(&[]))
    };
    let pages = match rest.first() {
        Some(spec) => parse_page_list(spec, count)?,
        None => (0..count).collect(),
    };
    let mut changes = k_pdf::Changes::default();
    for &p in &pages {
        k_pdf::edit::crop_page(&doc, p, rect, &mut changes)?;
    }
    let all: Vec<(usize, usize)> = (0..count).map(|p| (0, p)).collect();
    k_pdf::write_document_with_changes(&[&doc], &all, &changes, std::fs::File::create(output)?)?;
    println!("wrote {output} ({} pages cropped)", pages.len());
    Ok(())
}

fn rotate(args: &[String]) -> CliResult {
    let (input, output) = (&args[0], &args[1]);
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let degrees: i32 = args[2].parse().map_err(|_| format!("{:?} isn't a number of degrees", args[2]))?;
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    let pages = match args.get(3) {
        Some(spec) => parse_page_list(spec, count)?,
        None => (0..count).collect(),
    };
    let mut changes = k_pdf::Changes::default();
    for &p in &pages {
        k_pdf::edit::rotate_page(&doc, p, degrees, &mut changes)?;
    }
    let all: Vec<(usize, usize)> = (0..count).map(|p| (0, p)).collect();
    k_pdf::write_document_with_changes(&[&doc], &all, &changes, std::fs::File::create(output)?)?;
    println!("wrote {output}: {} pages turned {degrees}°", pages.len());
    Ok(())
}

fn redact(args: &[String]) -> CliResult {
    let (input, output) = (&args[0], &args[1]);
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    // Areas to redact on each page.
    let mut areas: Vec<(usize, Vec<[f32; 4]>)> = Vec::new();
    if args[2] == "--text" {
        let words = args.get(3).ok_or("expected the words to redact after --text")?;
        let pages = match args.get(4) {
            Some(spec) => parse_page_list(spec, count)?,
            None => (0..count).collect(),
        };
        for p in pages {
            let found = k_pdf::edit::find_text(&doc, p, words)?;
            if !found.is_empty() {
                areas.push((p, found));
            }
        }
        if areas.is_empty() {
            return Err(format!("{words:?} wasn't found").into());
        }
    } else {
        let page: usize = args[2].parse::<usize>().map_err(|_| "invalid page number")?;
        if page == 0 || page > count {
            return Err(format!("there is no page {page}").into());
        }
        let n: Vec<f32> = args.get(3..7).ok_or("expected <left> <top> <right> <bottom>")?.iter().map(|v| v.parse::<f32>()).collect::<Result<_, _>>()?;
        areas.push((page - 1, vec![[n[0], n[1], n[2], n[3]]]));
    }
    let mut changes = k_pdf::Changes::default();
    let mut total = k_pdf::edit::Redacted::default();
    for (p, a) in &areas {
        total += k_pdf::edit::redact_page(&doc, *p, a, &mut changes)?;
    }
    let all: Vec<(usize, usize)> = (0..count).map(|p| (0, p)).collect();
    k_pdf::write_document_with_changes(&[&doc], &all, &changes, std::fs::File::create(output)?)?;
    println!(
        "wrote {output}: {} areas on {} pages; removed {} characters, {} shapes, {} annotations; {} images blacked out, {} removed",
        areas.iter().map(|(_, a)| a.len()).sum::<usize>(),
        areas.len(),
        total.chars,
        total.shapes,
        total.annotations,
        total.images,
        total.images_removed
    );
    Ok(())
}

#[cfg(not(feature = "compress"))]
fn compress(_: &[String]) -> CliResult {
    Err("this build has no compression support (enable the `compress` feature)".into())
}

/// The text around `range` in `chars`, on one line.
fn context(chars: &[k_pdf::TextChar], range: &std::ops::Range<usize>) -> String {
    let piece = |r: std::ops::Range<usize>| k_pdf::chars_to_string(&chars[r]).split_whitespace().collect::<Vec<_>>().join(" ");
    let before = piece(range.start.saturating_sub(40)..range.start);
    let after = piece(range.end..(range.end + 40).min(chars.len()));
    let tail: String = before.chars().rev().take(30).collect::<Vec<_>>().into_iter().rev().collect();
    let head: String = after.chars().take(30).collect();
    format!("…{tail} [{}] {head}…", piece(range.clone()))
}

fn search(args: &[String]) -> CliResult {
    let (path, words) = (&args[0], &args[1]);
    let flag = |f: &str| args[2..].iter().any(|a| a == f);
    let query = k_pdf::search::Query::new(words, flag("--case"), flag("--words")).ok_or("nothing to search for")?;
    let doc = open_pdf(path)?;
    let pages = doc.pages()?;
    let mut extractor = TextExtractor::new(&doc);
    #[cfg(feature = "ocr")]
    let (mut ocr, mut renderer) = (None::<k_pdf::ocr::Ocr>, k_pdf::Renderer::new(&doc));
    let (mut total, mut in_images, mut found_pages, mut unread) = (0, 0, 0, 0);
    for (i, page) in pages.iter().enumerate() {
        let chars = extractor.extract_chars(page).unwrap_or_default();
        let mut hits: Vec<(String, bool)> = query.find(&chars).iter().map(|m| (context(&chars, &m.chars), false)).collect();
        #[cfg(feature = "ocr")]
        if !flag("--no-images") && k_pdf::ocr::page_has_images(&doc, page) {
            if ocr.is_none() {
                ocr = k_pdf::ocr::Ocr::find().ok();
            }
            match &ocr {
                Some(engine) => {
                    let read = k_pdf::ocr::read_page_images(engine, &doc, &mut renderer, page, &chars)?;
                    hits.extend(query.find_approximately(&read).iter().map(|m| (context(&read, &m.chars), true)));
                }
                None => unread += 1,
            }
        }
        if !hits.is_empty() {
            found_pages += 1;
        }
        for (text, image) in hits {
            total += 1;
            in_images += image as usize;
            println!("page {}: {text}{}", i + 1, if image { "  (in an image)" } else { "" });
        }
    }
    let s = |n: usize| if n == 1 { "" } else { "s" };
    println!("{total} match{} on {found_pages} page{}{}", if total == 1 { "" } else { "es" }, s(found_pages), if in_images > 0 { format!(" ({in_images} in images)") } else { String::new() });
    if unread > 0 {
        #[cfg(feature = "ocr")]
        eprintln!("note: images on {unread} page{} were not searched: {}", s(unread), k_pdf::ocr::not_installed());
    }
    Ok(())
}

#[cfg(not(feature = "ocr"))]
fn ocr(_: &[String]) -> CliResult {
    Err("this build can't read text in images (enable the `ocr` feature)".into())
}

#[cfg(feature = "ocr")]
fn ocr(args: &[String]) -> CliResult {
    let doc = open_pdf(&args[0])?;
    let pages = doc.pages()?;
    let only = match args.get(1).map(String::as_str) {
        Some("--page") => Some(args.get(2).and_then(|p| p.parse::<usize>().ok()).filter(|&p| p >= 1 && p <= pages.len()).ok_or("--page needs a page number")? - 1),
        Some(other) => return Err(format!("unknown option {other:?}").into()),
        None => None,
    };
    let engine = k_pdf::ocr::Ocr::find()?;
    let mut renderer = k_pdf::Renderer::new(&doc);
    let mut extractor = TextExtractor::new(&doc);
    for (i, page) in pages.iter().enumerate().filter(|(i, _)| only.is_none_or(|p| p == *i)) {
        let chars = extractor.extract_chars(page).unwrap_or_default();
        let start = std::time::Instant::now();
        let read = k_pdf::ocr::read_page_images(&engine, &doc, &mut renderer, page, &chars)?;
        if read.is_empty() {
            continue;
        }
        println!("--- page {} ({:.1} s)", i + 1, start.elapsed().as_secs_f32());
        println!("{}", k_pdf::chars_to_string(&read));
    }
    Ok(())
}

#[cfg(not(feature = "compress"))]
fn scan(_: &[String]) -> CliResult {
    Err("this build has no scanning support (enable the `compress` feature)".into())
}

#[cfg(feature = "compress")]
fn scan(args: &[String]) -> CliResult {
    use k_pdf::scan::{self, Image, Mode, ScanOptions};
    let output = &args[0];
    let (mut photos, mut mode, mut whole, mut straighten, mut corners) = (Vec::new(), Mode::Color, false, true, None);
    let mut handwriting = false;
    let mut rest = args[1..].iter();
    while let Some(a) = rest.next() {
        match a.as_str() {
            "--mode" => {
                let name = rest.next().ok_or("--mode needs color, gray, bw or original")?;
                mode = Mode::from_name(name).ok_or_else(|| format!("unknown mode {name:?} (color, gray, bw or original)"))?;
            }
            "--whole" => whole = true,
            "--no-straighten" => straighten = false,
            "--handwriting" => handwriting = true,
            "--corners" => {
                let v: Vec<f32> = rest
                    .next()
                    .ok_or("--corners needs 8 numbers")?
                    .split(',')
                    .map(|n| n.trim().parse::<f32>())
                    .collect::<Result<_, _>>()
                    .map_err(|_| "--corners needs 8 numbers separated by commas")?;
                if v.len() != 8 {
                    return Err("--corners needs 8 numbers separated by commas".into());
                }
                corners = Some([[v[0], v[1]], [v[2], v[3]], [v[4], v[5]], [v[6], v[7]]]);
            }
            _ => photos.push(a),
        }
    }
    if photos.is_empty() {
        return Err("no photos given".into());
    }
    if corners.is_some() && photos.len() > 1 {
        return Err("--corners can only be used with one photo".into());
    }
    let mut pdf = scan::PdfWriter::new(std::io::BufWriter::new(std::fs::File::create(output)?))?;
    let mut pages = 0;
    for path in &photos {
        // A PDF (a scan, or photos saved as a PDF): each page is scanned,
        // the whole page unless --corners are given.
        if path.to_lowercase().ends_with(".pdf") {
            let doc = open_pdf(path.as_str())?;
            let mut renderer = k_pdf::Renderer::new(&doc);
            for (i, page) in doc.pages()?.iter().enumerate() {
                let image = scan::pdf_page_image(&doc, &mut renderer, page, scan::PDF_PAGE_PIXELS)?;
                let quad = corners.unwrap_or_else(|| scan::whole(&image));
                println!("{path}, page {}: {}×{}", i + 1, image.width, image.height);
                pdf.add_page(&scan::scan(&image, &ScanOptions { mode, straighten, handwriting, ..ScanOptions::new(quad) }))?;
                pages += 1;
            }
            continue;
        }
        pages += 1;
        let photo = Image::open(path).map_err(|e| format!("{path}: {e}"))?;
        let found = if whole || corners.is_some() { None } else { scan::find_page(&photo) };
        let quad = corners.or(found).unwrap_or_else(|| scan::whole(&photo));
        match (corners, found) {
            (Some(_), _) => println!("{path}: {}×{}, page at the given corners", photo.width, photo.height),
            (None, Some(q)) => {
                let q: Vec<String> = q.iter().map(|p| format!("{:.0},{:.0}", p[0], p[1])).collect();
                println!("{path}: {}×{}, page found at {}", photo.width, photo.height, q.join(" "));
            }
            (None, None) => println!("{path}: {}×{}, using the whole photo", photo.width, photo.height),
        }
        let page = scan::scan(&photo, &ScanOptions { mode, straighten, handwriting, ..ScanOptions::new(quad) });
        pdf.add_page(&page)?;
    }
    pdf.finish()?;
    println!("wrote {output}: {pages} page{}", if pages == 1 { "" } else { "s" });
    Ok(())
}

#[cfg(not(feature = "compress"))]
fn images(_: &[String]) -> CliResult {
    Err("this build can't make PDFs from images (enable the `compress` feature)".into())
}

#[cfg(feature = "compress")]
fn images(args: &[String]) -> CliResult {
    let output = &args[0];
    let mut pdf = k_pdf::scan::PdfWriter::new(std::io::BufWriter::new(std::fs::File::create(output)?))?;
    for path in &args[1..] {
        let data = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
        pdf.add_image(&data, 0).map_err(|e| format!("{path}: {e}"))?;
    }
    pdf.finish()?;
    let n = args.len() - 1;
    println!("wrote {output}: {n} page{}", if n == 1 { "" } else { "s" });
    Ok(())
}

#[cfg(feature = "compress")]
fn compress(args: &[String]) -> CliResult {
    let (input, output) = (&args[0], &args[1]);
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let mut options = k_pdf::compress::CompressOptions::default();
    let mut custom_dpi: Option<u16> = None;
    let mut custom_jpeg_q: Option<u8> = None;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--brotli" => options.brotli = true,
            "--no-jpeg" => options.jpeg = false,
            "--best" => options.effort = k_pdf::compress::Effort::Best,
            "--quality" => {
                i += 1;
                let v = args.get(i).ok_or("--quality needs lossless, high, medium or low")?;
                options.images = k_pdf::compress::ImageQuality::from_id(v)
                    .ok_or("unknown --quality (expected lossless, high, medium or low)")?;
            }
            "--dpi" => {
                i += 1;
                let v = args.get(i).ok_or("--dpi needs a number (0 = keep original resolution)")?;
                custom_dpi = Some(v.parse::<u16>().map_err(|_| "invalid --dpi value")?);
            }
            "--jpeg-quality" => {
                i += 1;
                let v = args.get(i).ok_or("--jpeg-quality needs a number from 1 to 100")?;
                let q = v.parse::<u8>().map_err(|_| "invalid --jpeg-quality value")?;
                if !(1..=100).contains(&q) {
                    return Err("--jpeg-quality must be between 1 and 100".into());
                }
                custom_jpeg_q = Some(q);
            }
            other => return Err(format!("unknown option {other}").into()),
        }
        i += 1;
    }
    if custom_dpi.is_some() || custom_jpeg_q.is_some() {
        let base_dpi = options.images.max_dpi().map_or(150u16, |d| d.round() as u16);
        let base_q = options.images.jpeg_quality().unwrap_or(75);
        options.images = k_pdf::compress::ImageQuality::Custom {
            max_dpi: custom_dpi.unwrap_or(base_dpi),
            jpeg_quality: custom_jpeg_q.unwrap_or(base_q),
        };
    }
    if options.brotli {
        eprintln!("warning: {}", BROTLI_WARNING);
    }
    let doc = open_pdf(input)?;
    let before = std::fs::metadata(input)?.len();
    let mut file = std::io::BufWriter::new(std::fs::File::create(output)?);
    let report = k_pdf::compress::compress(&doc, &options, &mut file)?;
    file.flush()?;
    let pct = 100.0 * (1.0 - report.size as f64 / before.max(1) as f64);
    println!(
        "wrote {output}: {before} → {} bytes ({pct:.1}% smaller); {} streams recompressed ({} images shrunk, {} lossless JPEGs, {} with Brotli), {} duplicates merged",
        report.size, report.streams, report.images_shrunk, report.jpegs, report.brotli_streams, report.duplicates
    );
    if options.brotli && report.brotli_streams == 0 {
        println!("(Brotli didn't make any stream smaller, so the file stays compatible with every reader)");
    }
    Ok(())
}

#[cfg(feature = "compress")]
const BROTLI_WARNING: &str = "Brotli makes a PDF 2.0 file that only recent PDF readers can open \
(those supporting the PDF Association's 2026 Brotli extension). Older readers, many phone apps and \
printers will refuse it or show blank pages, and it is no longer valid PDF/A. Keep the original if \
you share the file.";

fn blocks(path: &str, page: &str) -> CliResult {
    let doc = open_pdf(path)?;
    let page: usize = page.parse::<usize>().map_err(|_| "invalid page number")?.max(1) - 1;
    let text = k_pdf::edit::page_text(&doc, page)?;
    for (i, b) in text.blocks.iter().enumerate() {
        let s: String = text.block_text(b).into_iter().map(|(c, _)| c).collect();
        let style = b.glyphs.first().map(|&g| text.style_of(&text.glyphs[g]));
        let style = style.map_or(String::new(), |s| {
            format!("{} {}{}{}pt", s.family, if s.bold { "bold " } else { "" }, if s.italic { "italic " } else { "" }, s.size)
        });
        let flag = if b.editable { "" } else { " (not editable)" };
        let short: String = s.chars().take(70).collect();
        println!("{i:3}: [{style}, {} lines, {:?}]{flag} {short:?}", b.lines.len(), b.align);
    }
    Ok(())
}

fn edit(input: &str, output: &str, page: &str, block: &str, new_text: &str) -> CliResult {
    use k_pdf::edit::{BlockEdit, TextStyle};
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let doc = open_pdf(input)?;
    let page: usize = page.parse::<usize>().map_err(|_| "invalid page number")?.max(1) - 1;
    let text = k_pdf::edit::page_text(&doc, page)?;
    let b = text.blocks.get(block.parse::<usize>().map_err(|_| "invalid block number")?).ok_or("no such block")?;
    let style: TextStyle = b.glyphs.first().map(|&g| text.style_of(&text.glyphs[g])).unwrap_or_default();
    let first = &b.lines[0];
    let edit = BlockEdit {
        page,
        remove: b.glyphs.clone(),
        runs: vec![(new_text.replace("\\n", "\n"), style)],
        left: b.lines.iter().map(|l| l.left).fold(f32::MAX, f32::min),
        width: b.rect[2] - b.rect[0],
        first_baseline: first.baseline,
        line_spacing: b.line_spacing,
        align: b.align,
        indent: b.indent,
        wrap: b.lines.len() > 1,
    };
    let mut changes = k_pdf::Changes::default();
    k_pdf::edit::edit_text(&doc, &edit, &mut changes)?;
    let pages: Vec<(usize, usize)> = (0..doc.page_count()?).map(|p| (0, p)).collect();
    k_pdf::write_document_with_changes(&[&doc], &pages, &changes, std::fs::File::create(output)?)?;
    println!("wrote {output}");
    Ok(())
}

fn comments(path: &str) -> CliResult {
    use k_pdf::edit::annotate::CommentKind;
    let doc = open_pdf(path)?;
    let list = k_pdf::edit::annotate::comments(&doc)?;
    if list.is_empty() {
        println!("no comments");
    }
    for c in &list {
        let kind = match &c.kind {
            CommentKind::Highlight => "highlight".to_string(),
            CommentKind::Note => "note".to_string(),
            CommentKind::Other(k) => k.to_lowercase(),
        };
        let by = if c.author.is_empty() { String::new() } else { format!(" by {}", c.author) };
        println!("page {} {kind}{by}: {}", c.page + 1, c.text.replace('\n', " / "));
    }
    Ok(())
}

/// The name comments are signed with: the user's login name.
fn author() -> String {
    std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default()
}

fn highlight(args: &[String]) -> CliResult {
    let (input, output, words) = (&args[0], &args[1], &args[2]);
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let comment = match args.get(3).map(String::as_str) {
        Some("--comment") => args[4].as_str(),
        Some(other) => return Err(format!("unexpected {other:?}").into()),
        None => "",
    };
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    let mut changes = k_pdf::Changes::default();
    let mut found = 0;
    for p in 0..count {
        for area in k_pdf::edit::find_text(&doc, p, words)? {
            let color = k_pdf::edit::annotate::HIGHLIGHT_YELLOW;
            k_pdf::edit::annotate::add_highlight(&doc, p, &[area], color, comment, &author(), &mut changes)?;
            found += 1;
        }
    }
    if found == 0 {
        return Err(format!("{words:?} wasn't found").into());
    }
    let all: Vec<(usize, usize)> = (0..count).map(|p| (0, p)).collect();
    k_pdf::write_document_with_changes(&[&doc], &all, &changes, std::fs::File::create(output)?)?;
    println!("wrote {output}: {found} highlights");
    Ok(())
}

fn note(args: &[String]) -> CliResult {
    let (input, output) = (&args[0], &args[1]);
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    let page: usize = args[2].parse().map_err(|_| "invalid page number")?;
    if page == 0 || page > count {
        return Err(format!("there is no page {page}").into());
    }
    let (x, y): (f32, f32) = (args[3].parse()?, args[4].parse()?);
    let mut changes = k_pdf::Changes::default();
    let color = k_pdf::edit::annotate::HIGHLIGHT_YELLOW;
    k_pdf::edit::annotate::add_note(&doc, page - 1, [x, y], color, &args[5], &author(), &mut changes)?;
    let all: Vec<(usize, usize)> = (0..count).map(|p| (0, p)).collect();
    k_pdf::write_document_with_changes(&[&doc], &all, &changes, std::fs::File::create(output)?)?;
    println!("wrote {output}");
    Ok(())
}

fn blank(args: &[String]) -> CliResult {
    let size = match args.get(1).map(|s| s.to_ascii_lowercase()) {
        None => (612.0, 792.0),
        Some(s) if s == "letter" => (612.0, 792.0),
        Some(s) if s == "a4" => (595.276, 841.89),
        Some(s) => {
            let (w, h) = s.split_once('x').ok_or("the size is letter, a4 or <width>x<height> in points")?;
            (w.parse::<f32>()?, h.parse::<f32>()?)
        }
    };
    if !(size.0 >= 3.0 && size.1 >= 3.0 && size.0 <= 14_400.0 && size.1 <= 14_400.0) {
        return Err("pages are 3 to 14,400 points on each side".into());
    }
    std::fs::write(&args[0], k_pdf::edit::fields::blank_document(size.0, size.1))?;
    println!("wrote {}", args[0]);
    Ok(())
}

fn add_field(args: &[String]) -> CliResult {
    use k_pdf::edit::fields::{FieldSpec, NewField};
    let (input, output) = (&args[0], &args[1]);
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let kind = match args[2].as_str() {
        "text" => NewField::Text,
        "check" | "checkbox" => NewField::CheckBox,
        "dropdown" => NewField::Dropdown,
        other => return Err(format!("unknown field kind \"{other}\" (text, check or dropdown)").into()),
    };
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    let page: usize = args[4].parse().map_err(|_| "invalid page number")?;
    if page == 0 || page > count {
        return Err(format!("there is no page {page}").into());
    }
    let mut rect = [0.0f32; 4];
    for (i, v) in args[5..9].iter().enumerate() {
        rect[i] = v.parse().map_err(|_| format!("invalid number \"{v}\""))?;
    }
    let mut spec = FieldSpec { name: args[3].clone(), ..FieldSpec::default() };
    let mut rest = args[9..].iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--multiline" => spec.multiline = true,
            "--required" => spec.required = true,
            "--size" => spec.font_size = rest.next().ok_or("--size needs a number")?.parse()?,
            "--options" => spec.options = rest.next().ok_or("--options needs a list")?.split(',').map(|o| o.trim().to_string()).collect(),
            "--tooltip" => spec.tooltip = rest.next().ok_or("--tooltip needs a text")?.clone(),
            other => return Err(format!("unknown option \"{other}\"").into()),
        }
    }
    let mut changes = k_pdf::Changes::default();
    k_pdf::edit::fields::add_field(&doc, page - 1, rect, kind, &spec, &mut changes)?;
    let all: Vec<(usize, usize)> = (0..count).map(|p| (0, p)).collect();
    k_pdf::write_document_with_changes(&[&doc], &all, &changes, std::fs::File::create(output)?)?;
    println!("wrote {output}");
    Ok(())
}

#[cfg(not(all(feature = "compress", feature = "render")))]
fn sign_fonts() -> CliResult {
    Err("this build has no fonts for signatures (enable the `render` feature)".into())
}

/// Lists the handwriting fonts typed signatures can use.
#[cfg(all(feature = "compress", feature = "render"))]
fn sign_fonts() -> CliResult {
    for f in k_pdf::edit::fonts::handwriting_fonts() {
        println!("{f}");
    }
    Ok(())
}

#[cfg(not(feature = "compress"))]
fn sign(_: &[String]) -> CliResult {
    Err("this build can't read signatures from images (enable the `compress` feature)".into())
}

#[cfg(feature = "compress")]
fn sign(args: &[String]) -> CliResult {
    use k_pdf::scan::Ink;
    let (input, output) = (&args[0], &args[1]);
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let number = |v: &String| v.parse::<f32>().map_err(|_| format!("invalid number \"{v}\""));
    let page: usize = args[2].parse().map_err(|_| "invalid page number")?;
    let (left, top, width) = (number(&args[3])?, number(&args[4])?, number(&args[5])?);
    let (mut from, mut source_page, mut area, mut ink) = (None, 1usize, None, Ink::Original);
    let (mut text, mut font) = (None, None);
    let mut rest = args[6..].iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--from" => from = Some(rest.next().ok_or("--from needs a file")?),
            "--text" => text = Some(rest.next().ok_or("--text needs a name")?),
            "--font" => font = Some(rest.next().ok_or("--font needs a font family")?),
            "--source-page" => source_page = rest.next().ok_or("--source-page needs a number")?.parse().map_err(|_| "invalid page number")?,
            "--area" => {
                let v: Vec<u32> = rest
                    .next()
                    .ok_or("--area needs 4 numbers")?
                    .split(',')
                    .map(|n| n.trim().parse())
                    .collect::<Result<_, _>>()
                    .map_err(|_| "--area needs 4 whole numbers separated by commas")?;
                area = Some(<[u32; 4]>::try_from(v).map_err(|_| "--area needs 4 numbers")?);
            }
            "--ink" => {
                ink = match rest.next().map(String::as_str) {
                    Some("original") => Ink::Original,
                    Some("black") => Ink::Black,
                    Some("blue") => Ink::Blue,
                    _ => return Err("--ink needs original, black or blue".into()),
                }
            }
            other => return Err(format!("unknown option \"{other}\"").into()),
        }
    }
    let signature = match (from, text) {
        (Some(_), Some(_)) => return Err("use either --from or --text, not both".into()),
        (None, None) => return Err("--from (a photo or scan of the signature) or --text (a name to write) is needed".into()),
        (None, Some(text)) => typed(text, font.map(String::as_str), ink)?,
        (Some(from), None) => lifted(from, source_page, area, ink)?,
    };
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    if page == 0 || page > count {
        return Err(format!("there is no page {page}").into());
    }
    let height = width * signature.height as f32 / signature.width as f32;
    let mut changes = k_pdf::Changes::default();
    k_pdf::edit::place_image(&doc, page - 1, signature.width, signature.height, &signature.rgba, [left, top, left + width, top + height], &mut changes)?;
    let all: Vec<(usize, usize)> = (0..count).map(|p| (0, p)).collect();
    k_pdf::write_document_with_changes(&[&doc], &all, &changes, std::fs::File::create(output)?)?;
    println!("wrote {output}: a {}×{} pixel signature, {width:.0}×{height:.0} pt", signature.width, signature.height);
    Ok(())
}

/// The signature lifted off a photo or scan (an image, or a page of a PDF).
#[cfg(feature = "compress")]
fn lifted(from: &str, source_page: usize, area: Option<[u32; 4]>, ink: k_pdf::scan::Ink) -> Result<k_pdf::scan::Signature, Box<dyn std::error::Error>> {
    use k_pdf::scan::{self, Image};
    let image = if from.to_lowercase().ends_with(".pdf") {
        let source = open_pdf(from)?;
        let pages = source.pages()?;
        let p = pages.get(source_page.wrapping_sub(1)).ok_or_else(|| format!("{from} has no page {source_page}"))?;
        scan::pdf_page_image(&source, &mut k_pdf::Renderer::new(&source), p, scan::PDF_PAGE_PIXELS)?
    } else {
        Image::open(from)?
    };
    let area = area.unwrap_or([0, 0, image.width, image.height]);
    Ok(scan::lift_signature(&image, area, ink).ok_or("no signature found there: the area looks like blank paper")?)
}

#[cfg(all(feature = "compress", not(feature = "render")))]
fn typed(_: &str, _: Option<&str>, _: k_pdf::scan::Ink) -> Result<k_pdf::scan::Signature, Box<dyn std::error::Error>> {
    Err("this build has no fonts for signatures (enable the `render` feature)".into())
}

/// A name written in a handwriting font, at 160 pixels to the em.
#[cfg(all(feature = "compress", feature = "render"))]
fn typed(text: &str, font: Option<&str>, ink: k_pdf::scan::Ink) -> Result<k_pdf::scan::Signature, Box<dyn std::error::Error>> {
    use k_pdf::edit::fonts;
    let family = match font {
        Some(f) => f.to_string(),
        None => fonts::handwriting_fonts().into_iter().next().ok_or("no handwriting font is installed (try --font with any font)")?,
    };
    let (data, index) = fonts::family_font(&family, true).ok_or_else(|| format!("the font \"{family}\" isn't installed"))?;
    Ok(k_pdf::scan::typed_signature(text, &data, index, 160.0, ink).ok_or_else(|| format!("\"{family}\" has none of the letters of \"{text}\""))?)
}
fn outline(path: &str) -> CliResult {
    let doc = open_pdf(path)?;
    let pages = doc.pages()?;
    let items = k_pdf::outline(&doc, &pages);
    if items.is_empty() {
        println!("no outline");
    }
    for item in &items {
        let target = match &item.target {
            Some(k_pdf::LinkTarget::Page { page, .. }) => format!("page {}", page + 1),
            Some(k_pdf::LinkTarget::Uri(uri)) => uri.clone(),
            None => "-".into(),
        };
        println!("{}{}  ({target})", "  ".repeat(item.level), item.title);
    }
    Ok(())
}

fn form(path: &str) -> CliResult {
    use k_pdf::{FieldKind, FieldValue};
    let doc = open_pdf(path)?;
    let fields = k_pdf::form_fields(&doc)?;
    if fields.is_empty() {
        println!("no form fields");
    }
    for f in &fields {
        let kind = match &f.kind {
            FieldKind::Text { multiline: true, .. } => "text (multi-line)".to_string(),
            FieldKind::Text { .. } => "text".to_string(),
            FieldKind::CheckBox => "check box".to_string(),
            FieldKind::Radio => {
                let states: Vec<_> = f.widgets.iter().filter_map(|w| w.on_state.clone()).collect();
                format!("radio [{}]", states.join(", "))
            }
            FieldKind::ComboBox { options, .. } | FieldKind::ListBox { options, .. } => {
                let o: Vec<_> = options.iter().map(|o| o.value.as_str()).collect();
                format!("choice [{}]", o.join(", "))
            }
            FieldKind::PushButton => "button".to_string(),
            FieldKind::Signature => "signature".to_string(),
        };
        let value = match &f.value {
            FieldValue::Text(t) => format!("{t:?}"),
            FieldValue::Button(Some(s)) => format!("on ({s})"),
            FieldValue::Button(None) => "off".to_string(),
            FieldValue::Choice(c) => format!("{c:?}"),
            FieldValue::None => String::new(),
        };
        let page = f.widgets.first().map_or(String::new(), |w| format!("p{} ", w.page + 1));
        let ro = if f.read_only { " (read-only)" } else { "" };
        println!("{page}{:?}: {kind}{ro} = {value}", f.name);
    }
    Ok(())
}

fn fill(input: &str, output: &str, assignments: &[String]) -> CliResult {
    use k_pdf::{FieldKind, FieldValue};
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let doc = open_pdf(input)?;
    let fields = k_pdf::form_fields(&doc)?;
    let mut values = Vec::new();
    for a in assignments {
        let (name, value) = a.split_once('=').ok_or_else(|| format!("expected name=value, got '{a}'"))?;
        let field = fields.iter().find(|f| f.name == name).ok_or_else(|| format!("no field named '{name}'"))?;
        let v = match &field.kind {
            FieldKind::Text { .. } => FieldValue::Text(value.replace("\\n", "\n")),
            FieldKind::CheckBox => match value {
                "on" | "yes" | "true" | "1" => FieldValue::Button(field.widgets.iter().find_map(|w| w.on_state.clone())),
                "off" | "no" | "false" | "0" => FieldValue::Button(None),
                state => FieldValue::Button(Some(state.to_string())),
            },
            FieldKind::Radio => FieldValue::Button((value != "off").then(|| value.to_string())),
            FieldKind::ComboBox { .. } | FieldKind::ListBox { .. } => {
                FieldValue::Choice(value.split('|').map(str::to_string).collect())
            }
            _ => return Err(format!("field '{name}' can't be filled in").into()),
        };
        values.push((field.id, v));
    }
    let changes = k_pdf::fill_form(&doc, &fields, &values)?;
    let pages: Vec<(usize, usize)> = (0..doc.page_count()?).map(|p| (0, p)).collect();
    k_pdf::write_document_with_changes(&[&doc], &pages, &changes, std::fs::File::create(output)?)?;
    println!("wrote {output} ({} fields filled)", values.len());
    Ok(())
}

fn merge(output: &str, inputs: &[String]) -> CliResult {
    let out_path = std::path::Path::new(output).canonicalize().ok();
    if inputs.iter().any(|i| std::path::Path::new(i).canonicalize().ok() == out_path && out_path.is_some()) {
        return Err("the output must be a different file than the inputs".into());
    }
    let docs: Vec<Document> = inputs.iter().map(open_pdf).collect::<Result<_, _>>()?;
    let mut pages = Vec::new();
    for (d, doc) in docs.iter().enumerate() {
        pages.extend((0..doc.page_count()?).map(|p| (d, p)));
    }
    let refs: Vec<&Document> = docs.iter().collect();
    k_pdf::write_document(&refs, &pages, std::fs::File::create(output)?)?;
    println!("wrote {output} ({} pages)", pages.len());
    Ok(())
}

/// Parses "3,1,2" or "5-10,1-4" (1-based) into 0-based page indices.
fn parse_page_list(spec: &str, count: usize) -> Result<Vec<usize>, String> {
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let page = |s: &str| -> Result<usize, String> {
            match s.trim().parse::<usize>() {
                Ok(n) if (1..=count).contains(&n) => Ok(n - 1),
                _ => Err(format!("invalid page '{s}' (the document has {count} pages)")),
            }
        };
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (page(a)?, page(b)?);
                if a <= b { out.extend(a..=b) } else { out.extend((b..=a).rev()) }
            }
            None => out.push(page(part)?),
        }
    }
    if out.is_empty() {
        return Err("no pages given".into());
    }
    Ok(out)
}

/// Saves a copy of a protected PDF without its password.
fn decrypt(input: &str, output: &str) -> CliResult {
    let doc = open_pdf(input)?;
    if doc.encryption().is_none() {
        return Err(format!("{input} isn't protected by a password").into());
    }
    let pages: Vec<(usize, usize)> = (0..doc.page_count()?).map(|p| (0, p)).collect();
    let options = k_pdf::WriteOptions { decrypt: true, ..Default::default() };
    k_pdf::write_document_with_options(&[&doc], &pages, &k_pdf::Changes::default(), &options, std::fs::File::create(output)?)?;
    println!("wrote {output}");
    Ok(())
}

fn info(path: &str) -> CliResult {
    let doc = open_pdf(path)?;
    let pages = doc.pages()?;
    println!("File:       {path}");
    println!("Version:    PDF {}", doc.version());
    println!("Pages:      {}", pages.len());
    println!("Objects:    {}", doc.object_count());
    println!("Encrypted:  {}", doc.encryption().map_or("no".to_string(), |how| format!("yes ({how})")));
    if doc.was_repaired() {
        println!("Repaired:   yes (cross-reference table was damaged and rebuilt)");
    }
    match doc.metadata() {
        Ok(m) => {
            let fields = [
                ("Title", m.title),
                ("Author", m.author),
                ("Subject", m.subject),
                ("Keywords", m.keywords),
                ("Creator", m.creator),
                ("Producer", m.producer),
                ("Created", m.creation_date),
                ("Modified", m.mod_date),
            ];
            for (label, value) in fields {
                // Metadata is untrusted: keep control characters off the terminal.
                let clean = value.map(|v| v.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>());
                if let Some(v) = clean.filter(|v| !v.trim().is_empty()) {
                    println!("{:<11} {}", format!("{label}:"), v.trim());
                }
            }
        }
        Err(e) => println!("Metadata:   unavailable ({e})"),
    }
    if let Some(first) = pages.first() {
        let [x0, y0, x1, y1] = first.media_box(&doc);
        let (w, h) = (x1 - x0, y1 - y0);
        println!(
            "Page size:  {w:.0} x {h:.0} pt ({:.1} x {:.1} mm){}",
            w * 25.4 / 72.0,
            h * 25.4 / 72.0,
            if first.rotation() != 0 { format!(", rotated {}°", first.rotation()) } else { String::new() }
        );
    }
    Ok(())
}

fn text(args: &[String]) -> CliResult {
    let path = args.first().ok_or("missing file")?;
    let only_page: Option<usize> = match args.get(1).map(String::as_str) {
        Some("--page") => Some(args.get(2).ok_or("--page needs a number")?.parse()?),
        Some(other) => return Err(format!("unknown option '{other}'").into()),
        None => None,
    };
    let doc = open_pdf(path)?;
    let pages = doc.pages()?;
    let mut extractor = TextExtractor::new(&doc);
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    let selected: Vec<(usize, &k_pdf::Page)> = match only_page {
        Some(n) if n >= 1 && n <= pages.len() => vec![(n, &pages[n - 1])],
        Some(n) => return Err(format!("page {n} out of range (document has {} pages)", pages.len()).into()),
        None => pages.iter().enumerate().map(|(i, p)| (i + 1, p)).collect(),
    };
    for (i, (_, page)) in selected.iter().enumerate() {
        if i > 0 {
            out.write_all(b"\x0C")?; // form feed between pages, like pdftotext
        }
        match extractor.extract_page(page) {
            Ok(t) => out.write_all(t.as_bytes())?,
            Err(e) => eprintln!("warning: page {}: {e}", selected[i].0),
        }
    }
    Ok(())
}

fn object(args: &[String]) -> CliResult {
    let path = args.first().ok_or("missing file")?;
    let num: u32 = args.get(1).ok_or("missing object number")?.parse()?;
    let rest = &args[2..];
    let decode = rest.iter().any(|a| a == "--decode");
    let generation: u16 = rest.iter().find(|a| *a != "--decode").map(|g| g.parse()).transpose()?.unwrap_or(0);

    let doc = open_pdf(path)?;
    let obj = doc.get_object(ObjRef::new(num, generation))?;
    match (&obj, decode) {
        (Object::Stream(s), true) => {
            let decoded = doc.decode_stream_full(s)?;
            if let Some(f) = decoded.remaining_filter {
                eprintln!("note: data is still /{} encoded", String::from_utf8_lossy(&f));
            }
            std::io::stdout().write_all(&decoded.data)?;
        }
        (_, true) => return Err(format!("object {num} {generation} is a {}, not a stream", obj.type_name()).into()),
        _ => println!("{obj}"),
    }
    Ok(())
}

#[cfg(not(feature = "render"))]
fn render(_: &[String]) -> CliResult {
    Err("this build has no rendering support (enable the `render` feature)".into())
}

#[cfg(feature = "render")]
fn render(args: &[String]) -> CliResult {
    let [path, page, out, rest @ ..] = args else { return Err("usage: render <file.pdf> <page> <out.png>".into()) };
    let page: usize = page.parse()?;
    let (mut scale, mut dark) = (2.0, false);
    let mut options = rest.iter();
    while let Some(flag) = options.next() {
        match flag.as_str() {
            "--scale" => scale = options.next().ok_or("--scale needs a value")?.parse()?,
            "--dark" => dark = true,
            other => return Err(format!("unknown option {other}").into()),
        }
    }
    let doc = open_pdf(path)?;
    let page = doc.page(page.wrapping_sub(1))?.ok_or("page out of range")?;
    let start = std::time::Instant::now();
    let mut renderer = k_pdf::Renderer::new(&doc);
    renderer.set_dark_pages(dark);
    let img = renderer.render_page(&page, scale)?;
    eprintln!("rendered {}x{} in {:.0} ms", img.width, img.height, start.elapsed().as_secs_f64() * 1000.0);
    write_png(out, img.width, img.height, &img.pixels)?;
    Ok(())
}

/// Writes premultiplied RGBA pixels as a PNG: RGB when every pixel is
/// opaque (a rendered page usually is), each row filtered with "Up" (good
/// for pages, whose rows mostly repeat the one above) and compressed at a
/// fast level on all cores. tiny-skia's encoder compresses harder on one
/// core and took about half the time of `render`.
#[cfg(feature = "render")]
fn write_png(path: &str, width: u32, height: u32, rgba: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let opaque = rgba.chunks_exact(4).all(|p| p[3] == 255);
    let channels = if opaque { 3 } else { 4 };
    let (w, h) = (width as usize, height as usize);
    let stride = w * channels;
    // Row `y` unpremultiplied, in the output's channels.
    let unpack = |y: usize, row: &mut [u8]| {
        for (out, px) in row.chunks_exact_mut(channels).zip(rgba[y * w * 4..(y + 1) * w * 4].chunks_exact(4)) {
            let a = px[3] as u32;
            for c in 0..3 {
                out[c] = if opaque || a == 255 { px[c] } else if a == 0 { 0 } else { ((px[c] as u32 * 255 + a / 2) / a).min(255) as u8 };
            }
            if !opaque {
                out[3] = px[3];
            }
        }
    };
    // Rows are filtered and compressed piece by piece on several threads,
    // so the filtered image is never in memory as a whole.
    let pieces = k_pdf::zlib::pieces_for((stride + 1) * h).min(h.max(1));
    let rows_per = h.div_ceil(pieces).max(1);
    let idat = k_pdf::zlib::compress_pieces(pieces, 2, |i, feed| {
        let (mut prev, mut row, mut line) = (vec![0u8; stride], vec![0u8; stride], vec![0u8; stride + 1]);
        let first = i * rows_per;
        if first > 0 && first < h {
            unpack(first - 1, &mut prev);
        }
        for y in first..(first + rows_per).min(h) {
            unpack(y, &mut row);
            line[0] = 2; // Up
            for ((o, &v), &up) in line[1..].iter_mut().zip(&row).zip(&prev) {
                *o = v.wrapping_sub(up);
            }
            feed(&line);
            std::mem::swap(&mut prev, &mut row);
        }
    });

    let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
    file.write_all(b"\x89PNG\r\n\x1a\n")?;
    let chunk = |file: &mut std::io::BufWriter<std::fs::File>, kind: &[u8; 4], data: &[u8]| -> std::io::Result<()> {
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        file.write_all(&(data.len() as u32).to_be_bytes())?;
        file.write_all(kind)?;
        file.write_all(data)?;
        file.write_all(&crc.sum().to_be_bytes())
    };
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, if opaque { 2 } else { 6 }, 0, 0, 0]); // 8-bit RGB or RGBA
    chunk(&mut file, b"IHDR", &ihdr)?;
    chunk(&mut file, b"IDAT", &idat)?;
    chunk(&mut file, b"IEND", &[])?;
    file.flush()
}

fn read_cmd(args: &[String]) -> CliResult {
    let mut path = None;
    let mut mode = k_pdf::read::ReadMode::Content;
    let mut only_page: Option<usize> = None;
    #[cfg(feature = "tts")]
    let mut math_engine = k_pdf::tts::MathSpeechEngine::Deterministic;
    #[cfg(feature = "tts")]
    let mut llm_model = k_pdf::tts::LlmModelId::Qwen3_0_6B;
    #[cfg(feature = "tts")]
    let mut llm_endpoint = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => {
                i += 1;
                let v = args.get(i).ok_or("--mode needs content or everything")?;
                mode = k_pdf::read::ReadMode::from_id(v).ok_or("expected --mode content or everything")?;
            }
            "--page" => {
                i += 1;
                let p: usize = args.get(i).ok_or("--page needs a page number")?.parse()?;
                if p == 0 {
                    return Err("page numbers start at 1".into());
                }
                only_page = Some(p - 1);
            }
            #[cfg(feature = "tts")]
            "--math" => {
                i += 1;
                let v = args.get(i).ok_or("--math needs deterministic or hybrid-llm")?;
                math_engine = k_pdf::tts::MathSpeechEngine::from_id(v)
                    .ok_or("expected --math deterministic or hybrid-llm")?;
            }
            #[cfg(feature = "tts")]
            "--llm-model" => {
                i += 1;
                let v = args.get(i).ok_or("--llm-model needs a catalog model id (e.g. qwen3-0.6b)")?;
                llm_model = k_pdf::tts::LlmModelId::from_id(v)
                    .ok_or("unknown --llm-model (try qwen3-0.6b, smollm2-360m, qwen2.5-0.5b, gemma-3-1b, qwen2.5-1.5b)")?;
            }
            #[cfg(feature = "tts")]
            "--llm-endpoint" => {
                i += 1;
                llm_endpoint = args.get(i).ok_or("--llm-endpoint needs an http:// URL")?.clone();
            }
            s if s.starts_with('-') => return Err(format!("unknown option: {s}").into()),
            s => path = Some(s),
        }
        i += 1;
    }
    let path = path.ok_or("expected a PDF path")?;
    let doc = open_pdf(path)?;
    let pages = doc.pages()?;
    let mut extractor = TextExtractor::new(&doc);
    let mut extracted: Vec<(f32, f32, Vec<k_pdf::TextChar>)> = Vec::with_capacity(pages.len());
    for page in &pages {
        let (w, h) = page.display_size(&doc);
        let chars = extractor.extract_chars(page)?;
        extracted.push((w as f32, h as f32, chars));
    }
    let inputs: Vec<k_pdf::read::PageInput<'_>> = extracted
        .iter()
        .map(|(w, h, c)| k_pdf::read::PageInput { width: *w, height: *h, chars: c })
        .collect();
    let units = k_pdf::read::plan_document(&inputs, mode);

    #[cfg(feature = "tts")]
    let rewriter = if math_engine == k_pdf::tts::MathSpeechEngine::HybridLlm {
        let settings = k_pdf::tts::TtsSettings::load();
        let stop = std::sync::atomic::AtomicBool::new(false);
        let ep = if llm_endpoint.is_empty() { settings.llm_endpoint.as_str() } else { llm_endpoint.as_str() };
        Some(k_pdf::tts::LlmRewriter::start(llm_model, settings.custom_dir.as_deref(), ep, &stop)?)
    } else {
        None
    };

    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for (idx, u) in units.iter().enumerate() {
        if let Some(p) = only_page
            && u.page != p
            && !u.spans.iter().any(|s| s.page == p)
        {
            continue;
        }
        let kind = match u.kind {
            k_pdf::read::UnitKind::Title => "TITLE",
            k_pdf::read::UnitKind::Heading => "HEAD",
            k_pdf::read::UnitKind::Paragraph => "BODY",
            k_pdf::read::UnitKind::Raw => "RAW",
        };
        #[cfg(feature = "tts")]
        let spoken = if let Some(rw) = &rewriter
            && u.has_math
        {
            let prev = idx.checked_sub(1).and_then(|p| units.get(p)).map(|pu| pu.text.as_str());
            let stop = std::sync::atomic::AtomicBool::new(false);
            rw.rewrite(&u.raw_text, &u.text, prev, &stop)
        } else {
            u.text.clone()
        };
        #[cfg(not(feature = "tts"))]
        let spoken = u.text.clone();
        writeln!(out, "[{:>3} p.{} {kind}] {}", idx + 1, u.page + 1, spoken)?;
    }
    out.flush()?;
    Ok(())
}

#[cfg(feature = "tts")]
fn voices_cmd(args: &[String]) -> CliResult {
    let mut settings = k_pdf::tts::TtsSettings::load();
    let probe_dir = settings.custom_dir.clone().or_else(k_pdf::tts::user_voices_dir);
    let hw = k_pdf::tts::HardwareReport::scan(probe_dir.as_deref());

    // `k-pdf-cli voices setup <model-id>` — automatic isolated runtime setup.
    if args.first().is_some_and(|s| s == "setup") {
        let model_arg = args
            .get(1)
            .ok_or("usage: k-pdf-cli voices setup <chatterbox|orpheus-3b|f5-tts|csm-1b>")?;
        let id = k_pdf::tts::VoiceModelId::from_id(model_arg)
            .ok_or("unknown voice model id (try: chatterbox, orpheus-3b, f5-tts, csm-1b)")?;
        let target_dir = probe_dir
            .ok_or("could not determine voices directory; set K_PDF_TTS_MODELS")?;
        let compat = hw.evaluate(id.spec());
        println!("[{}] {}", compat.status.badge(), compat.headline);
        for n in &compat.notes {
            println!("  • {n}");
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let rt_dir = k_pdf::tts::setup_runtime(&target_dir, id, &hw, &cancel, |p| {
            println!("[{}/{}] {} {}", p.step_index + 1, p.step_count, p.stage, p.detail);
        })?;
        settings.model = id;
        settings.speaker = settings.effective_speaker_for(id);
        let _ = settings.save();
        println!(
            "Ready! Installed {} in {} and set as active Read Aloud voice.",
            id.spec().name,
            rt_dir.display()
        );
        return Ok(());
    }

    let filter = args.first().and_then(|s| k_pdf::tts::VoiceModelId::from_id(s));

    println!("Hardware scan:");
    println!("  CPU:      {} threads · {} {} · {}", hw.cpu_cores, hw.arch, hw.simd, hw.cpu_name);
    println!("  Memory:   {}", hw.ram_summary());
    println!("  GPU/VRAM: {}", hw.gpu_summary());
    if let Some(free_mb) = hw.free_disk_mb {
        println!("  Disk:     {:.1} GB free in voices location", free_mb as f64 / 1024.0);
    }
    println!(
        "  Helpers:  espeak-ng={}  python3={}  docker={}",
        if hw.has_espeak { "yes" } else { "no" },
        if hw.has_python { "yes" } else { "no" },
        if hw.has_docker { "yes" } else { "no" },
    );
    println!();

    for id in k_pdf::tts::VoiceModelId::ALL {
        if let Some(f) = filter
            && f != id
        {
            continue;
        }
        let spec = id.spec();
        let compat = hw.evaluate(spec);
        let status = match spec.backend {
            k_pdf::tts::VoiceBackend::NativeCpu => {
                if let Some(dir) = k_pdf::tts::find_voice_model(id, settings.custom_dir.as_deref()) {
                    format!("installed in {}", dir.display())
                } else {
                    format!("not downloaded ({:.0} MB)", spec.total_bytes() as f64 / 1_000_000.0)
                }
            }
            k_pdf::tts::VoiceBackend::LocalServer { .. } => {
                if let Some(dir) = k_pdf::tts::find_managed_runtime(id, settings.custom_dir.as_deref()) {
                    format!("installed (auto-starts) in {}", k_pdf::tts::runtime_dir(&dir, id).display())
                } else {
                    format!("not set up — run `k-pdf-cli voices setup {}`", id.id())
                }
            }
        };
        println!("[{}] {} ({}) — {}", compat.status.badge(), spec.name, id.id(), status);
        println!("  Verdict:  {}", compat.headline);
        for n in &compat.notes {
            println!("  Note:     {n}");
        }
        println!("  Hardware: {}", spec.hardware.summary);
        println!("  About:    {}", spec.what_to_know);
        if filter.is_some() {
            println!("  Setup:\n    {}", spec.setup_instructions.replace('\n', "\n    "));
        }
        println!();
    }
    if filter.is_none() {
        println!("Tip: run `k-pdf-cli voices setup <model-id>` to auto-install a GPU/CPU runtime, or `k-pdf-cli voices <model-id>` for details.");
    }
    Ok(())
}

#[cfg(not(feature = "tts"))]
fn voices_cmd(_args: &[String]) -> CliResult {
    Err("k-pdf-cli was built without the `tts` feature".into())
}

#[cfg(feature = "tts")]
fn speak_cmd(args: &[String]) -> CliResult {
    let text = &args[0];
    let out_path = &args[1];
    let mut model: Option<k_pdf::tts::VoiceModelId> = None;
    let mut speaker: Option<String> = None;
    let mut speed = 1.0f32;
    let mut dir: Option<std::path::PathBuf> = None;
    let mut endpoint: Option<String> = None;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--model" => {
                i += 1;
                let v = args.get(i).ok_or("--model needs a model id")?;
                model = Some(k_pdf::tts::VoiceModelId::from_id(v).ok_or(
                    "unknown TTS model id (try: supertonic-2, kokoro-82m, piper-lessac, piper-ryan, piper-cori, chatterbox, orpheus-3b, f5-tts, csm-1b)",
                )?);
            }
            "--speaker" => {
                i += 1;
                speaker = Some(args.get(i).ok_or("--speaker needs a speaker id")?.clone());
            }
            "--speed" => {
                i += 1;
                speed = args.get(i).ok_or("--speed needs a number")?.parse()?;
            }
            "--dir" => {
                i += 1;
                dir = Some(std::path::PathBuf::from(args.get(i).ok_or("--dir needs a path")?));
            }
            "--endpoint" => {
                i += 1;
                endpoint = Some(args.get(i).ok_or("--endpoint needs a URL")?.clone());
            }
            s => return Err(format!("unknown option: {s}").into()),
        }
        i += 1;
    }
    let mut settings = k_pdf::tts::TtsSettings::load();
    if let Some(m) = model {
        settings.model = m;
    }
    if let Some(d) = dir {
        settings.custom_dir = Some(d);
    }
    if let Some(ep) = &endpoint {
        settings.set_endpoint_for(settings.model, ep);
    }
    let (voices_dir, id) = k_pdf::tts::find_active_voice_model(&settings)
        .ok_or("no neural voice model installed; download one in k-pdf Read Aloud Voices or run `k-pdf-cli voices`")?;
    let eff_speaker = speaker.unwrap_or_else(|| settings.effective_speaker_for(id));
    let ep_str = settings.endpoint_for(id);
    let ep_opt = (!ep_str.is_empty()).then_some(ep_str.as_str());
    let never_stop = std::sync::atomic::AtomicBool::new(false);
    let mut engine = k_pdf::tts::TtsEngine::load_with_endpoint(&voices_dir, id, &eff_speaker, ep_opt, &never_stop)?;
    let audio = engine.synthesize(text, speed)?;
    let wav = k_pdf::tts::encode_wav(&audio);
    std::fs::write(out_path, &wav)?;
    let dur = audio.samples.len() as f32 / audio.sample_rate.max(1) as f32;
    println!(
        "wrote {out_path} ({:.2} s, {} Hz, {} samples, model={}, speaker={})",
        dur,
        audio.sample_rate,
        audio.samples.len(),
        id.id(),
        eff_speaker,
    );
    Ok(())
}

#[cfg(not(feature = "tts"))]
fn speak_cmd(_args: &[String]) -> CliResult {
    Err("k-pdf-cli was built without the `tts` feature".into())
}

fn update_cmd(args: &[String]) -> CliResult {
    let check_only = args.iter().any(|a| a == "--check");
    let current = k_pdf::update::Version::current();
    println!("k-pdf v{current} — checking GitHub Releases…");
    match k_pdf::update::check_for_updates()? {
        k_pdf::update::CheckResult::UpToDate { latest, .. } => {
            println!("Already up to date (latest release is v{latest}).");
            Ok(())
        }
        k_pdf::update::CheckResult::Available(rel) => {
            println!("Update available: {} ({})", rel.title, rel.asset.name);
            if !rel.notes.is_empty() {
                println!("\n{}\n", rel.notes);
            }
            if check_only {
                println!("Run `k-pdf-cli update` to download and replace the installed copy in place.");
                return Ok(());
            }
            let cancel = std::sync::atomic::AtomicBool::new(false);
            let mut last_pct = 101u64;
            let stage = k_pdf::update::download_and_apply(&rel, &[], &cancel, |st| match st {
                k_pdf::update::UpdateStage::Downloading { downloaded, total } if total > 0 => {
                    let pct = (downloaded * 100 / total).min(100);
                    if pct != last_pct && (pct == 100 || pct.abs_diff(last_pct) >= 10) {
                        last_pct = pct;
                        eprintln!("  downloading: {pct}% ({downloaded} / {total} bytes)");
                    }
                }
                k_pdf::update::UpdateStage::Verifying => eprintln!("  verifying SHA-256…"),
                k_pdf::update::UpdateStage::Extracting => eprintln!("  extracting…"),
                k_pdf::update::UpdateStage::Installing => eprintln!("  replacing installed files…"),
                _ => {}
            })?;
            match stage {
                k_pdf::update::UpdateStage::ReadyToRestart { handoff_started: true, .. } => {
                    println!("Update to v{} staged; replacing installed files now.", rel.version);
                }
                _ => {
                    println!("Updated k-pdf to v{} in place.", rel.version);
                }
            }
            Ok(())
        }
    }
}

fn parse_hex_color(s: &str) -> Result<[f32; 3], Box<dyn std::error::Error>> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 {
        return Err(format!("invalid color '{s}' (expected #RRGGBB)").into());
    }
    let r = u8::from_str_radix(&hex[0..2], 16)?;
    let g = u8::from_str_radix(&hex[2..4], 16)?;
    let b = u8::from_str_radix(&hex[4..6], 16)?;
    Ok([r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0])
}

fn save_changed_pdf(doc: &Document, input: &str, output: &str, changes: &k_pdf::Changes) -> CliResult {
    if std::path::Path::new(input).canonicalize().ok() == std::path::Path::new(output).canonicalize().ok() {
        return Err("the output must be a different file than the input".into());
    }
    let count = doc.page_count()?;
    let order: Vec<(usize, usize)> = (0..count).map(|p| (0, p)).collect();
    k_pdf::write_document_with_changes(&[doc], &order, changes, std::fs::File::create(output)?)?;
    Ok(())
}

fn watermark_cmd(args: &[String]) -> CliResult {
    let (input, output, text) = (&args[0], &args[1], &args[2]);
    let mut wm = k_pdf::edit::Watermark { kind: k_pdf::edit::WatermarkKind::Text(text.clone()), ..Default::default() };
    let mut pages_spec: Option<&str> = None;
    let mut i = 3;
    while i < args.len() {
        match args[i].as_str() {
            "--angle" if i + 1 < args.len() => {
                wm.angle_deg = args[i + 1].parse()?;
                i += 2;
            }
            "--opacity" if i + 1 < args.len() => {
                wm.opacity = args[i + 1].parse()?;
                i += 2;
            }
            "--size" if i + 1 < args.len() => {
                wm.size = args[i + 1].parse()?;
                i += 2;
            }
            "--color" if i + 1 < args.len() => {
                wm.color = parse_hex_color(&args[i + 1])?;
                i += 2;
            }
            "--tile" => {
                wm.position = k_pdf::edit::WatermarkPosition::Tile;
                i += 1;
            }
            "--behind" => {
                wm.layer = k_pdf::edit::WatermarkLayer::Behind;
                i += 1;
            }
            "--pages" if i + 1 < args.len() => {
                pages_spec = Some(&args[i + 1]);
                i += 2;
            }
            other => return Err(format!("unknown watermark option '{other}'").into()),
        }
    }
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    let pages = match pages_spec {
        Some(spec) => parse_page_list(spec, count)?,
        None => (0..count).collect(),
    };
    let mut changes = k_pdf::Changes::default();
    let n = k_pdf::edit::add_watermark(&doc, &pages, &wm, &mut changes)?;
    save_changed_pdf(&doc, input, output, &changes)?;
    println!("wrote {output}: watermarked {n} pages");
    Ok(())
}

fn header_footer_cmd(args: &[String]) -> CliResult {
    let (input, output) = (&args[0], &args[1]);
    let mut hf = k_pdf::edit::HeaderFooter::default();
    let mut pages_spec: Option<&str> = None;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--header-left" if i + 1 < args.len() => {
                hf.header_left = args[i + 1].clone();
                i += 2;
            }
            "--header-center" if i + 1 < args.len() => {
                hf.header_center = args[i + 1].clone();
                i += 2;
            }
            "--header-right" if i + 1 < args.len() => {
                hf.header_right = args[i + 1].clone();
                i += 2;
            }
            "--footer-left" if i + 1 < args.len() => {
                hf.footer_left = args[i + 1].clone();
                i += 2;
            }
            "--footer-center" if i + 1 < args.len() => {
                hf.footer_center = args[i + 1].clone();
                i += 2;
            }
            "--footer-right" if i + 1 < args.len() => {
                hf.footer_right = args[i + 1].clone();
                i += 2;
            }
            "--size" if i + 1 < args.len() => {
                hf.size = args[i + 1].parse()?;
                i += 2;
            }
            "--color" if i + 1 < args.len() => {
                hf.color = parse_hex_color(&args[i + 1])?;
                i += 2;
            }
            "--start" if i + 1 < args.len() => {
                hf.start_number = args[i + 1].parse()?;
                i += 2;
            }
            "--title" if i + 1 < args.len() => {
                hf.title = args[i + 1].clone();
                i += 2;
            }
            "--skip-first" => {
                hf.skip_first_page = true;
                i += 1;
            }
            "--rule" => {
                hf.header_rule = true;
                hf.footer_rule = true;
                i += 1;
            }
            "--pages" if i + 1 < args.len() => {
                pages_spec = Some(&args[i + 1]);
                i += 2;
            }
            other => return Err(format!("unknown header-footer option '{other}'").into()),
        }
    }
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    let pages = match pages_spec {
        Some(spec) => parse_page_list(spec, count)?,
        None => (0..count).collect(),
    };
    let mut changes = k_pdf::Changes::default();
    let n = k_pdf::edit::add_header_footer(&doc, &pages, &hf, Some(count), &mut changes)?;
    save_changed_pdf(&doc, input, output, &changes)?;
    println!("wrote {output}: stamped headers/footers on {n} pages");
    Ok(())
}

fn page_numbers_cmd(args: &[String]) -> CliResult {
    let (input, output) = (&args[0], &args[1]);
    let mut pn = k_pdf::edit::PageNumbers::default();
    let mut pages_spec: Option<&str> = None;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--position" if i + 1 < args.len() => {
                pn.position = k_pdf::edit::PageNumberPos::parse(&args[i + 1])
                    .ok_or_else(|| format!("unknown position '{}'", args[i + 1]))?;
                i += 2;
            }
            "--format" if i + 1 < args.len() => {
                pn.format = args[i + 1].clone();
                i += 2;
            }
            "--style" if i + 1 < args.len() => {
                pn.style = k_pdf::edit::NumberStyle::parse(&args[i + 1])
                    .ok_or_else(|| format!("unknown number style '{}'", args[i + 1]))?;
                i += 2;
            }
            "--start" if i + 1 < args.len() => {
                pn.start_number = args[i + 1].parse()?;
                i += 2;
            }
            "--size" if i + 1 < args.len() => {
                pn.size = args[i + 1].parse()?;
                i += 2;
            }
            "--color" if i + 1 < args.len() => {
                pn.color = parse_hex_color(&args[i + 1])?;
                i += 2;
            }
            "--skip-first" => {
                pn.skip_first_page = true;
                i += 1;
            }
            "--pages" if i + 1 < args.len() => {
                pages_spec = Some(&args[i + 1]);
                i += 2;
            }
            other => return Err(format!("unknown page-numbers option '{other}'").into()),
        }
    }
    let doc = open_pdf(input)?;
    let count = doc.page_count()?;
    let pages = match pages_spec {
        Some(spec) => parse_page_list(spec, count)?,
        None => (0..count).collect(),
    };
    let mut changes = k_pdf::Changes::default();
    let n = k_pdf::edit::add_page_numbers(&doc, &pages, &pn, Some(count), &mut changes)?;
    save_changed_pdf(&doc, input, output, &changes)?;
    println!("wrote {output}: numbered {n} pages");
    Ok(())
}
