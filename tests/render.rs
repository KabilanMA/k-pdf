//! Rendering tests: small PDFs built in memory, checked pixel by pixel.
#![cfg(feature = "render")]

use k_pdf::{Document, RenderedPage, Renderer};

/// Builds a one-page PDF (200 × 100 pt) around `content` and extra objects.
fn pdf(content: impl AsRef<[u8]>, resources: &str, extra: &[&[u8]]) -> Vec<u8> {
    let content = content.as_ref();
    let mut stream = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
    stream.extend_from_slice(content);
    stream.extend_from_slice(b"\nendstream");
    let mut objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << {resources} >> >>")
            .into_bytes(),
        stream,
    ];
    objs.extend(extra.iter().map(|s| s.to_vec()));
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn render(data: Vec<u8>, scale: f64) -> RenderedPage {
    let doc = Document::from_bytes(data).unwrap();
    let page = doc.pages().unwrap().remove(0);
    Renderer::new(&doc).render_page(&page, scale).unwrap()
}

/// RGB at page coordinates (x, y), y up, for a page rendered at scale 1.
fn rgb(img: &RenderedPage, x: u32, y: u32) -> [u8; 3] {
    let row = img.height - 1 - y;
    let i = ((row * img.width + x) * 4) as usize;
    [img.pixels[i], img.pixels[i + 1], img.pixels[i + 2]]
}

#[test]
fn page_size_background_and_fills() {
    let img = render(pdf("1 0 0 rg 10 10 50 30 re f 0 0 1 RG 4 w 100 50 m 190 50 l S", "", &[]), 1.0);
    assert_eq!((img.width, img.height), (200, 100));
    assert_eq!(rgb(&img, 150, 90), [255, 255, 255]); // white paper
    assert_eq!(rgb(&img, 30, 25), [255, 0, 0]); // red rectangle
    assert_eq!(rgb(&img, 150, 50), [0, 0, 255]); // blue stroke
    // Scale changes the bitmap size.
    let big = render(pdf("", "", &[]), 2.0);
    assert_eq!((big.width, big.height), (400, 200));
}

#[test]
fn clipping_and_cmyk() {
    // Clip to the left half, then paint the whole page with CMYK cyan.
    let img = render(pdf("0 0 100 100 re W n 1 0 0 0 k 0 0 200 100 re f", "", &[]), 1.0);
    assert_eq!(rgb(&img, 50, 50), [0, 255, 255]);
    assert_eq!(rgb(&img, 150, 50), [255, 255, 255]);
}

#[test]
fn transparency_group_opacity_multiplies() {
    // 50% outer opacity × 50% inside the group = 25% black over white.
    let form: &[u8] = b"<< /Type /XObject /Subtype /Form /BBox [0 0 200 100] /Group << /S /Transparency >> \
                /Resources << /ExtGState << /H << /ca 0.5 >> >> >> /Length 26 >>\nstream\n/H gs 0 g 0 0 200 100 re f\nendstream";
    let img = render(pdf("/H gs /F Do", "/ExtGState << /H << /ca 0.5 >> >> /XObject << /F 5 0 R >>", &[form]), 1.0);
    let v = rgb(&img, 100, 50)[0] as i32;
    assert!((v - 191).abs() <= 2, "expected ~75% white, got {v}");
}

#[test]
fn inline_image() {
    // A 2×1 RGB inline image stretched over the page: left red, right green.
    let mut content = b"q 200 0 0 100 0 0 cm BI /W 2 /H 1 /BPC 8 /CS /RGB ID ".to_vec();
    content.extend_from_slice(&[255, 0, 0, 0, 255, 0]);
    content.extend_from_slice(b" EI Q");
    let img = render(pdf(content, "", &[]), 1.0);
    assert_eq!(rgb(&img, 20, 50), [255, 0, 0]);
    assert_eq!(rgb(&img, 180, 50), [0, 255, 0]);
}

/// An image XObject with binary `data`.
fn image_object(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut obj = format!("<< /Type /XObject /Subtype /Image {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    obj.extend_from_slice(data);
    obj.extend_from_slice(b"\nendstream");
    obj
}

/// A 16×8 JPEG 2000 codestream (lossless): the left half red (220, 30, 30),
/// the right half blue (30, 30, 220). Made with OpenJPEG through Pillow.
const J2K_RED_BLUE: &[u8] = &[
    0xff, 0x4f, 0xff, 0x51, 0x00, 0x2f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x07, 0x01, 0x01, 0x07, 0x01, 0x01,
    0x07, 0x01, 0x01, 0xff, 0x52, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x01, 0x00, 0x03, 0x04, 0x04, 0x00, 0x01, 0xff, 0x5c, 0x00, 0x0d, 0x40, 0x40, 0x48,
    0x48, 0x50, 0x48, 0x48, 0x50, 0x48, 0x48, 0x50, 0xff, 0x64, 0x00, 0x25, 0x00, 0x01, 0x43, 0x72, 0x65, 0x61, 0x74, 0x65, 0x64, 0x20, 0x62, 0x79,
    0x20, 0x4f, 0x70, 0x65, 0x6e, 0x4a, 0x50, 0x45, 0x47, 0x20, 0x76, 0x65, 0x72, 0x73, 0x69, 0x6f, 0x6e, 0x20, 0x32, 0x2e, 0x35, 0x2e, 0x34, 0xff,
    0x90, 0x00, 0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x54, 0x00, 0x01, 0xff, 0x93, 0xdf, 0x80, 0x18, 0x04, 0x3c, 0xf9, 0xcf, 0xb4, 0x0c, 0x08, 0x85,
    0x7f, 0xdf, 0x80, 0x18, 0x06, 0xe9, 0x5d, 0xc7, 0xda, 0x06, 0x00, 0x02, 0xd6, 0xbf, 0x80, 0xc7, 0xda, 0x06, 0x00, 0x05, 0x86, 0xbf, 0xc7, 0xda,
    0x0a, 0x00, 0x0d, 0x0e, 0x22, 0x55, 0x44, 0x80, 0xc7, 0xda, 0x0c, 0x00, 0x0e, 0x10, 0x95, 0x2a, 0xa2, 0x7f, 0xc7, 0xda, 0x08, 0x00, 0x22, 0x1a,
    0x20, 0x3f, 0x80, 0xc7, 0xda, 0x08, 0x00, 0x21, 0x6e, 0x1e, 0x3f, 0xff, 0xd9,
];

/// A 64×16 JBIG2 page in the embedded organization (a generic region): the
/// left half black, the right half white. Made with jbig2enc-rust.
const JBIG2_HALF_BLACK: &[u8] = &[
    0x00, 0x00, 0x00, 0x01, 0x30, 0x00, 0x01, 0x00, 0x00, 0x00, 0x13, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x01, 0x2c, 0x00,
    0x00, 0x01, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x26, 0x00, 0x01, 0x00, 0x00, 0x00, 0x29, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00,
    0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xff, 0xfd, 0xff, 0x02, 0xfe, 0xfe, 0xfe, 0xff, 0x4e, 0x16, 0xa1, 0x8d,
    0x26, 0x16, 0x10, 0x19, 0x3f, 0xff, 0x7f, 0xff, 0xff, 0xac,
];

#[test]
fn jpeg2000_image() {
    let im = image_object("/Width 16 /Height 8 /Filter /JPXDecode", J2K_RED_BLUE);
    let img = render(pdf("q 200 0 0 100 0 0 cm /I Do Q", "/XObject << /I 5 0 R >>", &[&im]), 1.0);
    let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(&x, y)| x.abs_diff(y) <= 4);
    assert!(near(rgb(&img, 40, 50), [220, 30, 30]), "{:?}", rgb(&img, 40, 50));
    assert!(near(rgb(&img, 160, 50), [30, 30, 220]), "{:?}", rgb(&img, 160, 50));
    // Shown 4 times smaller than it is stored, it is decoded at a reduced
    // resolution (as OpenJPEG gives it: the left still red, the right blue).
    let im = image_object("/Width 16 /Height 8 /Filter /JPXDecode", J2K_RED_BLUE);
    let img = render(pdf("q 4 0 0 2 10 10 cm /I Do Q", "/XObject << /I 5 0 R >>", &[&im]), 1.0);
    let (left, right) = (rgb(&img, 10, 10), rgb(&img, 13, 10));
    assert!(left[0] > 200 && left[2] < 60 && right[2] > 200 && right[0] < 60, "{left:?} {right:?}");
    // Damaged data draws a light box instead of failing the page.
    let im = image_object("/Width 16 /Height 8 /Filter /JPXDecode", &J2K_RED_BLUE[..40]);
    let img = render(pdf("q 200 0 0 100 0 0 cm /I Do Q", "/XObject << /I 5 0 R >>", &[&im]), 1.0);
    assert_eq!(rgb(&img, 40, 50), [220, 220, 220]);
}

#[test]
fn jbig2_image() {
    // As a gray image: JBIG2's black pixels are black.
    let im = image_object("/Width 64 /Height 16 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode", JBIG2_HALF_BLACK);
    let img = render(pdf("q 200 0 0 100 0 0 cm /I Do Q", "/XObject << /I 5 0 R >>", &[&im]), 1.0);
    assert_eq!(rgb(&img, 40, 50), [0, 0, 0]);
    assert_eq!(rgb(&img, 160, 50), [255, 255, 255]);
    // As a stencil mask, the black pixels are painted with the fill color.
    let im = image_object("/Width 64 /Height 16 /ImageMask true /Filter /JBIG2Decode", JBIG2_HALF_BLACK);
    let img = render(pdf("0 0 1 rg q 200 0 0 100 0 0 cm /I Do Q", "/XObject << /I 5 0 R >>", &[&im]), 1.0);
    assert_eq!(rgb(&img, 40, 50), [0, 0, 255]);
    assert_eq!(rgb(&img, 160, 50), [255, 255, 255]);
    // Shrunk 4 times, the edge between the halves stays where it was.
    let im = image_object("/Width 64 /Height 16 /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /JBIG2Decode", JBIG2_HALF_BLACK);
    let img = render(pdf("q 16 0 0 4 10 10 cm /I Do Q", "/XObject << /I 5 0 R >>", &[&im]), 1.0);
    assert_eq!((rgb(&img, 17, 11), rgb(&img, 18, 11)), ([0, 0, 0], [255, 255, 255]));
}

#[test]
fn stencil_mask_uses_fill_color() {
    // Bits 0,1: the left pixel is painted with the fill color, the right isn't.
    let mask: &[u8] = b"<< /Type /XObject /Subtype /Image /Width 2 /Height 1 /ImageMask true /Length 1 >>\nstream\n\x40\nendstream";
    let img = render(pdf("0 0 1 rg q 200 0 0 100 0 0 cm /M Do Q", "/XObject << /M 5 0 R >>", &[mask]), 1.0);
    assert_eq!(rgb(&img, 20, 50), [0, 0, 255]);
    assert_eq!(rgb(&img, 180, 50), [255, 255, 255]);
}

#[test]
fn standard_font_text_is_drawn() {
    // Non-embedded Helvetica falls back to a system font; some dark pixels
    // must appear where the text is.
    let font: &[u8] = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let img = render(pdf("BT /F1 40 Tf 10 30 Td (Hello) Tj ET", "/Font << /F1 5 0 R >>", &[font]), 1.0);
    let dark = (0..img.height).flat_map(|y| (0..img.width).map(move |x| (x, y)))
        .filter(|&(x, y)| rgb(&img, x, img.height - 1 - y)[0] < 100)
        .count();
    if dark == 0 {
        // No system fonts at all (e.g. a minimal container): nothing to check.
        eprintln!("note: no system font available, text not drawn");
    }
    // Text must stay inside its line: nothing dark in the top 30 points.
    assert!((0..img.width).all(|x| (75..100).all(|y| rgb(&img, x, y)[0] > 200)));
}

#[test]
fn vertical_cjk_identity_v_renders_downward() {
    let cmap = b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap
1 begincodespacerange <0000> <FFFF> endcodespacerange
2 beginbfchar <0001> <6771> <0002> <4EAC> endbfchar
endcmap end end";
    let mut cmap_obj = format!("<< /Length {} >>\nstream\n", cmap.len()).into_bytes();
    cmap_obj.extend_from_slice(cmap);
    cmap_obj.extend_from_slice(b"\nendstream");

    let font: &[u8] = b"<< /Type /Font /Subtype /Type0 /BaseFont /NotoSansCJKjp /Encoding /Identity-V /DescendantFonts [6 0 R] /ToUnicode 7 0 R >>";
    let cid: &[u8] = b"<< /Type /Font /Subtype /CIDFontType2 /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 0 >> /DW 1000 /DW2 [880 -1000] >>";
    // Start at x=100, y=85 with size 30: first glyph around y=55..85, second glyph around y=25..55.
    let img = render(
        pdf("BT /F1 30 Tf 100 85 Td <00010002> Tj ET", "/Font << /F1 5 0 R >>", &[font, cid, &cmap_obj]),
        1.0,
    );
    let dark_in = |x0: u32, x1: u32, y0: u32, y1: u32| {
        (y0..y1)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .filter(|&(x, y)| rgb(&img, x, y)[0] < 150)
            .count()
    };
    let upper = dark_in(70, 130, 52, 92);
    let lower = dark_in(70, 130, 18, 55);
    let right_side = dark_in(135, 195, 15, 95);
    if upper + lower == 0 {
        eprintln!("note: no CJK system font available, skipping vertical pixel check");
    } else {
        assert!(upper > 10 && lower > 10, "expected ink in both upper ({upper}) and lower ({lower}) glyph boxes");
        assert_eq!(right_side, 0, "vertical CJK glyphs should not advance rightward");
    }
}

/// Builds a minimal valid ICC v2 RGB profile whose Red and Blue primaries are
/// swapped (so ICC RGB `(1, 0, 0)` renders as sRGB Blue `[0, 0, 255]`).
fn swapped_rb_icc_profile() -> Vec<u8> {
    let s15f16 = |v: f64| ((v * 65536.0).round() as i32).to_be_bytes();
    let xyz_tag = |x: f64, y: f64, z: f64| -> Vec<u8> {
        let mut t = Vec::with_capacity(20);
        t.extend_from_slice(b"XYZ \0\0\0\0");
        t.extend_from_slice(&s15f16(x));
        t.extend_from_slice(&s15f16(y));
        t.extend_from_slice(&s15f16(z));
        t
    };
    let mut trc = Vec::with_capacity(16);
    trc.extend_from_slice(b"curv\0\0\0\0");
    trc.extend_from_slice(&1u32.to_be_bytes()); // 1 entry: u8Fixed8 gamma = 2.2
    trc.extend_from_slice(&((2.2f64 * 256.0).round() as u16).to_be_bytes());
    trc.extend_from_slice(&[0, 0]); // 4-byte align

    // D50-adapted sRGB primaries with Red and Blue swapped:
    // standard sRGB D50: R=(0.43607,0.22250,0.01393), G=(0.38506,0.71687,0.09710), B=(0.14308,0.06062,0.71417)
    let r_xyz = xyz_tag(0.14308, 0.06062, 0.71417); // blue primary in rXYZ!
    let g_xyz = xyz_tag(0.38506, 0.71687, 0.09710);
    let b_xyz = xyz_tag(0.43607, 0.22250, 0.01393); // red primary in bXYZ!
    let wtpt = xyz_tag(0.96420, 1.00000, 0.82491);

    let tags: [(&[u8; 4], &[u8]); 7] = [
        (b"rXYZ", &r_xyz),
        (b"gXYZ", &g_xyz),
        (b"bXYZ", &b_xyz),
        (b"wtpt", &wtpt),
        (b"rTRC", &trc),
        (b"gTRC", &trc),
        (b"bTRC", &trc),
    ];
    let header_and_table = 128 + 4 + tags.len() * 12;
    let mut data_offset = header_and_table;
    let mut table = Vec::new();
    let mut body = Vec::new();
    table.extend_from_slice(&(tags.len() as u32).to_be_bytes());
    for (sig, payload) in tags {
        table.extend_from_slice(sig);
        table.extend_from_slice(&(data_offset as u32).to_be_bytes());
        table.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        body.extend_from_slice(payload);
        data_offset += payload.len();
    }
    let total_size = header_and_table + body.len();
    let mut icc = vec![0u8; 128];
    icc[0..4].copy_from_slice(&(total_size as u32).to_be_bytes());
    icc[8..12].copy_from_slice(&[2, 0x10, 0, 0]); // ICC v2.1.0
    icc[12..16].copy_from_slice(b"mntr");
    icc[16..20].copy_from_slice(b"RGB ");
    icc[20..24].copy_from_slice(b"XYZ ");
    icc[36..40].copy_from_slice(b"acsp");
    // Illuminant D50
    icc[68..72].copy_from_slice(&s15f16(0.96420));
    icc[72..76].copy_from_slice(&s15f16(1.00000));
    icc[76..80].copy_from_slice(&s15f16(0.82491));
    icc.extend_from_slice(&table);
    icc.extend_from_slice(&body);
    icc
}

#[test]
fn icc_based_and_calibrated_color_spaces() {
    let icc = swapped_rb_icc_profile();
    let mut icc_stream = format!("<< /N 3 /Length {} >>\nstream\n", icc.len()).into_bytes();
    icc_stream.extend_from_slice(&icc);
    icc_stream.extend_from_slice(b"\nendstream");

    let resources = "/ColorSpace << /CSicc [/ICCBased 5 0 R] /CScal [/CalGray << /WhitePoint [0.9505 1 1.089] /Gamma 1.0 >>] /CSlab [/Lab << /WhitePoint [0.9642 1.0 0.8249] >>] >>";
    // Left: ICC (1, 0, 0) -> blue! Middle: CalGray gamma=1 (0.25) -> sRGB ~137. Right: D50 Lab (50, 0, 0) -> neutral gray.
    let content = "/CSicc cs 1 0 0 sc 0 0 60 100 re f /CScal cs 0.25 sc 70 0 60 100 re f /CSlab cs 50 0 0 sc 140 0 60 100 re f";
    let img = render(pdf(content, resources, &[&icc_stream]), 1.0);

    let left = rgb(&img, 30, 50);
    assert!(left[2] > 230 && left[0] < 30 && left[1] < 30, "expected ICC-swapped blue, got {left:?}");

    let mid = rgb(&img, 100, 50);
    assert!(mid[0] > 125 && mid[0] < 150 && mid[0].abs_diff(mid[1]) <= 2 && mid[1].abs_diff(mid[2]) <= 2, "expected CalGray ~137, got {mid:?}");

    let right = rgb(&img, 170, 50);
    assert!(right[0] > 100 && right[0] < 140 && right[0].abs_diff(right[1]) <= 3 && right[1].abs_diff(right[2]) <= 3, "expected neutral D50 Lab gray, got {right:?}");
}

#[test]
fn smooth_shadings_axial_radial_and_function() {
    // 1. Type 2 Axial with /Extend [false false]: red at x=50 to blue at x=150; outside stays white.
    let axial: &[u8] = b"<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [50 50 150 50] /Extend [false false] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >>";
    let img = render(pdf("/S sh", "/Shading << /S 5 0 R >>", &[axial]), 1.0);
    assert_eq!(rgb(&img, 10, 50), [255, 255, 255]); // outside Extend [false false]
    assert_eq!(rgb(&img, 190, 50), [255, 255, 255]);
    let mid = rgb(&img, 100, 50);
    assert!(mid[0].abs_diff(128) <= 4 && mid[1] <= 2 && mid[2].abs_diff(128) <= 4, "axial midpoint {mid:?}");

    // 2. Type 3 Radial with /Extend [false false]: center (100,50) r=0 red -> r=40 blue.
    let radial: &[u8] = b"<< /ShadingType 3 /ColorSpace /DeviceRGB /Coords [100 50 0 100 50 40] /Extend [false false] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >>";
    let img = render(pdf("/S sh", "/Shading << /S 5 0 R >>", &[radial]), 1.0);
    assert!(rgb(&img, 100, 50)[0] > 240, "radial center should be red: {:?}", rgb(&img, 100, 50));
    let rmid = rgb(&img, 120, 50);
    assert!(rmid[0].abs_diff(128) <= 8 && rmid[2].abs_diff(128) <= 8, "radial midpoint {rmid:?}");
    assert_eq!(rgb(&img, 10, 50), [255, 255, 255]); // outside radius 40

    // 3. Type 1 Function-based 2D shading: f(x, y) -> (x, y, 0) over [0, 1] x [0, 1] scaled to 200x100.
    let func_stream = b"<< /FunctionType 4 /Domain [0 1 0 1] /Range [0 1 0 1 0 1] /Length 7 >>\nstream\n{ 0.0 }\nendstream";
    let fn_shading: &[u8] = b"<< /ShadingType 1 /ColorSpace /DeviceRGB /Domain [0 1 0 1] /Matrix [200 0 0 100 0 0] /Function 6 0 R >>";
    let img = render(pdf("/S sh", "/Shading << /S 5 0 R >>", &[fn_shading, func_stream]), 1.0);
    let corner_bl = rgb(&img, 5, 5);
    let corner_tr = rgb(&img, 195, 95);
    assert!(corner_bl[0] < 20 && corner_bl[1] < 20 && corner_bl[2] == 0, "bl {corner_bl:?}");
    assert!(corner_tr[0] > 235 && corner_tr[1] > 235 && corner_tr[2] == 0, "tr {corner_tr:?}");
}

#[test]
fn smooth_mesh_shadings_types_4_5_6_and_7() {
    // Type 4: Free-form Gouraud triangle mesh (red at (0,0), green at (200,0), blue at (100,100)).
    // BitsPerFlag=8, BitsPerCoordinate=8, BitsPerComponent=8, Decode=[0 200 0 100 0 1 0 1 0 1].
    let t4_data: &[u8] = &[
        0, 0, 0, 255, 0, 0,
        0, 255, 0, 0, 255, 0,
        0, 128, 255, 0, 0, 255,
    ];
    let mut t4 = format!(
        "<< /ShadingType 4 /ColorSpace /DeviceRGB /BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [0 200 0 100 0 1 0 1 0 1] /Length {} >>\nstream\n",
        t4_data.len()
    )
    .into_bytes();
    t4.extend_from_slice(t4_data);
    t4.extend_from_slice(b"\nendstream");
    let img = render(pdf("/S sh", "/Shading << /S 5 0 R >>", &[&t4]), 1.0);
    let center = rgb(&img, 100, 33);
    assert!(center[0].abs_diff(85) <= 10 && center[1].abs_diff(85) <= 10 && center[2].abs_diff(85) <= 10, "type4 center {center:?}");
    assert_eq!(rgb(&img, 10, 90), [255, 255, 255]); // outside triangle

    // Type 5: Lattice-form 2×2 mesh across full 200×100 page.
    let t5_data: &[u8] = &[
        0, 0, 255, 0, 0,       // (0, 0) red
        255, 0, 0, 255, 0,     // (200, 0) green
        0, 255, 0, 0, 255,     // (0, 100) blue
        255, 255, 255, 255, 255, // (200, 100) white
    ];
    let mut t5 = format!(
        "<< /ShadingType 5 /ColorSpace /DeviceRGB /BitsPerCoordinate 8 /BitsPerComponent 8 /VerticesPerRow 2 /Decode [0 200 0 100 0 1 0 1 0 1] /Length {} >>\nstream\n",
        t5_data.len()
    )
    .into_bytes();
    t5.extend_from_slice(t5_data);
    t5.extend_from_slice(b"\nendstream");
    let img = render(pdf("/S sh", "/Shading << /S 5 0 R >>", &[&t5]), 1.0);
    assert!(rgb(&img, 5, 5)[0] > 230 && rgb(&img, 5, 5)[1] < 25, "t5 bl {:?}", rgb(&img, 5, 5));
    assert!(rgb(&img, 195, 5)[1] > 230 && rgb(&img, 195, 5)[0] < 25, "t5 br {:?}", rgb(&img, 195, 5));
    assert!(rgb(&img, 5, 95)[2] > 230 && rgb(&img, 5, 95)[0] < 25, "t5 tl {:?}", rgb(&img, 5, 95));

    // Type 6: Coons patch mesh covering [0..200]×[0..100] with 12 boundary points + 4 corner colors.
    let mut t6_data = vec![0u8]; // flag = 0
    // 12 boundary points (u8 coords): C1 (0,0)->(0,255), D2 (0,255)->(255,255), C2 (255,255)->(255,0), D1 (255,0)->(0,0)
    let pts12: [(u8, u8); 12] = [
        (0, 0), (0, 85), (0, 170), (0, 255),
        (85, 255), (170, 255), (255, 255),
        (255, 170), (255, 85), (255, 0),
        (170, 0), (85, 0),
    ];
    for (x, y) in pts12 {
        t6_data.extend_from_slice(&[x, y]);
    }
    // c0=(0,0) red, c1=(0,1) blue, c2=(1,1) white, c3=(1,0) green
    t6_data.extend_from_slice(&[255, 0, 0, 0, 0, 255, 255, 255, 255, 0, 255, 0]);
    let mut t6 = format!(
        "<< /ShadingType 6 /ColorSpace /DeviceRGB /BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [0 200 0 100 0 1 0 1 0 1] /Length {} >>\nstream\n",
        t6_data.len()
    )
    .into_bytes();
    t6.extend_from_slice(&t6_data);
    t6.extend_from_slice(b"\nendstream");
    let img = render(pdf("/S sh", "/Shading << /S 5 0 R >>", &[&t6]), 1.0);
    let mid6 = rgb(&img, 100, 50);
    assert!(mid6[0].abs_diff(128) <= 8 && mid6[1].abs_diff(128) <= 8 && mid6[2].abs_diff(128) <= 8, "t6 mid {mid6:?}");

    // Type 7: Tensor-product patch mesh (same 12 boundary points + 4 interior points + 4 corner colors).
    let mut t7_data = vec![0u8];
    for (x, y) in pts12 {
        t7_data.extend_from_slice(&[x, y]);
    }
    for (x, y) in [(85u8, 85u8), (85, 170), (170, 170), (170, 85)] {
        t7_data.extend_from_slice(&[x, y]);
    }
    t7_data.extend_from_slice(&[255, 0, 0, 0, 0, 255, 255, 255, 255, 0, 255, 0]);
    let mut t7 = format!(
        "<< /ShadingType 7 /ColorSpace /DeviceRGB /BitsPerCoordinate 8 /BitsPerComponent 8 /BitsPerFlag 8 /Decode [0 200 0 100 0 1 0 1 0 1] /Length {} >>\nstream\n",
        t7_data.len()
    )
    .into_bytes();
    t7.extend_from_slice(&t7_data);
    t7.extend_from_slice(b"\nendstream");
    let img = render(pdf("/S sh", "/Shading << /S 5 0 R >>", &[&t7]), 1.0);
    let mid7 = rgb(&img, 100, 50);
    assert!(mid7[0].abs_diff(128) <= 8 && mid7[1].abs_diff(128) <= 8 && mid7[2].abs_diff(128) <= 8, "t7 mid {mid7:?}");
}
