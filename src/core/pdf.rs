//! A minimal PDF writer for release forms: A4 pages, the standard Helvetica and Courier fonts
//! (no embedding, WinAnsi encoding, so German letters work), lines, filled boxes and RGBA images.
//! Coordinates are in points from the bottom-left corner of the page.

use std::io::Write;

use anyhow::Result;
use flate2::{Compression, write::ZlibEncoder};

pub const PAGE_WIDTH: f32 = 595.0;
pub const PAGE_HEIGHT: f32 = 842.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Font {
    Regular,
    Bold,
    Mono,
}

impl Font {
    fn resource(self) -> &'static str {
        match self {
            Self::Regular => "F1",
            Self::Bold => "F2",
            Self::Mono => "F3",
        }
    }
}

struct Image {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
    alpha: Vec<u8>,
}

#[derive(Default)]
pub struct PdfDocument {
    pages: Vec<String>,
    images: Vec<Image>,
}

impl PdfDocument {
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a new page; later drawing goes onto it.
    pub fn add_page(&mut self) {
        self.pages.push(String::new());
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    fn ops(&mut self, page: usize) -> &mut String {
        if self.pages.is_empty() {
            self.pages.push(String::new());
        }
        let last = self.pages.len() - 1;
        &mut self.pages[page.min(last)]
    }

    fn current(&self) -> usize {
        self.pages.len().saturating_sub(1)
    }

    pub fn text(&mut self, x: f32, y: f32, size: f32, font: Font, text: &str) {
        let page = self.current();
        self.text_on(page, x, y, size, font, text);
    }

    /// Draws text on an earlier page (used for page footers once the page count is known).
    pub fn text_on(&mut self, page: usize, x: f32, y: f32, size: f32, font: Font, text: &str) {
        let encoded = encode_text(text);
        let ops = self.ops(page);
        ops.push_str(&format!(
            "BT /{} {size:.1} Tf {x:.2} {y:.2} Td ({encoded}) Tj ET\n",
            font.resource()
        ));
    }

    pub fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, gray: f32) {
        let page = self.current();
        self.ops(page).push_str(&format!(
            "{gray:.2} G {width:.2} w {x1:.2} {y1:.2} m {x2:.2} {y2:.2} l S\n"
        ));
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, width: f32, height: f32, rgb: [f32; 3]) {
        let page = self.current();
        self.ops(page).push_str(&format!(
            "{:.3} {:.3} {:.3} rg {x:.2} {y:.2} {width:.2} {height:.2} re f 0 g\n",
            rgb[0], rgb[1], rgb[2]
        ));
    }

    /// Adds an RGBA image (row-major, top row first) and returns its handle for [`Self::image`].
    pub fn add_image(&mut self, width: u32, height: u32, rgba: &[u8]) -> usize {
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        let mut alpha = Vec::with_capacity((width * height) as usize);
        for pixel in rgba.chunks_exact(4) {
            rgb.extend_from_slice(&pixel[..3]);
            alpha.push(pixel[3]);
        }
        self.images.push(Image {
            width,
            height,
            rgb,
            alpha,
        });
        self.images.len() - 1
    }

    pub fn image(&mut self, handle: usize, x: f32, y: f32, width: f32, height: f32) {
        let page = self.current();
        self.ops(page).push_str(&format!(
            "q {width:.2} 0 0 {height:.2} {x:.2} {y:.2} cm /Im{handle} Do Q\n"
        ));
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let mut pages = self.pages.clone();
        if pages.is_empty() {
            pages.push(String::new());
        }
        // Object numbers: 1 catalog, 2 page tree, 3-5 fonts, then two per image (picture and
        // alpha mask), then two per page (content stream and page).
        let image_base = 6;
        let page_base = image_base + 2 * self.images.len();
        let mut objects: Vec<Vec<u8>> = Vec::new();
        objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        let kids: Vec<String> = (0..pages.len())
            .map(|index| format!("{} 0 R", page_base + 2 * index + 1))
            .collect();
        objects.push(
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                pages.len()
            )
            .into_bytes(),
        );
        for name in ["Helvetica", "Helvetica-Bold", "Courier"] {
            objects.push(
                format!(
                    "<< /Type /Font /Subtype /Type1 /BaseFont /{name} /Encoding /WinAnsiEncoding >>"
                )
                .into_bytes(),
            );
        }
        for (index, image) in self.images.iter().enumerate() {
            let mask = image_base + 2 * index + 1;
            objects.push(stream(
                &format!(
                    "/Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /SMask {mask} 0 R",
                    image.width, image.height
                ),
                &image.rgb,
            )?);
            objects.push(stream(
                &format!(
                    "/Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceGray /BitsPerComponent 8",
                    image.width, image.height
                ),
                &image.alpha,
            )?);
        }
        let xobjects: String = (0..self.images.len())
            .map(|index| format!("/Im{index} {} 0 R ", image_base + 2 * index))
            .collect();
        for (index, content) in pages.iter().enumerate() {
            objects.push(
                format!(
                    "<< /Length {} >>\nstream\n{content}endstream",
                    content.len()
                )
                .into_bytes(),
            );
            objects.push(
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_WIDTH} {PAGE_HEIGHT}] /Contents {} 0 R /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R >> /XObject << {xobjects}>> >> >>",
                    page_base + 2 * index
                )
                .into_bytes(),
            );
        }

        let mut output = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(output.len());
            output.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
            output.extend_from_slice(object);
            output.extend_from_slice(b"\nendobj\n");
        }
        let xref = output.len();
        output.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for offset in offsets {
            output.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        output.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        Ok(output)
    }
}

fn stream(dictionary: &str, data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data)?;
    let compressed = encoder.finish()?;
    let mut object = format!(
        "<< {dictionary} /Filter /FlateDecode /Length {} >>\nstream\n",
        compressed.len()
    )
    .into_bytes();
    object.extend_from_slice(&compressed);
    object.extend_from_slice(b"\nendstream");
    Ok(object)
}

/// The WinAnsi code of a character, if it has one.
fn win_ansi(c: char) -> Option<u8> {
    let code = c as u32;
    match c {
        '€' => Some(0x80),
        '‚' => Some(0x82),
        '„' => Some(0x84),
        '…' => Some(0x85),
        '‘' => Some(0x91),
        '’' => Some(0x92),
        '“' => Some(0x93),
        '”' => Some(0x94),
        '•' => Some(0x95),
        '–' => Some(0x96),
        '—' => Some(0x97),
        _ if (0x20..0x7F).contains(&code) || (0xA0..=0xFF).contains(&code) => Some(code as u8),
        _ => None,
    }
}

/// Encodes text as the contents of a PDF string literal: printable ASCII as is (with `\`, `(`
/// and `)` escaped), other WinAnsi characters as octal escapes, the rest as `?`.
fn encode_text(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for c in text.chars() {
        let byte = match c {
            '\t' | '\n' | '\r' => b' ',
            _ => win_ansi(c).unwrap_or(b'?'),
        };
        match byte {
            b'\\' | b'(' | b')' => {
                encoded.push('\\');
                encoded.push(byte as char);
            }
            0x20..=0x7E => encoded.push(byte as char),
            _ => encoded.push_str(&format!("\\{byte:03o}")),
        }
    }
    encoded
}

/// Helvetica glyph widths (1/1000 em) for ASCII 32..=126.
const HELVETICA: [u16; 95] = [
    278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278, 278, 556, 556, 556,
    556, 556, 556, 556, 556, 556, 556, 278, 278, 584, 584, 584, 556, 1015, 667, 667, 722, 722, 667,
    611, 778, 722, 278, 500, 667, 556, 833, 722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667,
    667, 611, 278, 278, 278, 469, 556, 333, 556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500,
    222, 833, 556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, 334, 260, 334, 584,
];

/// The width of `text` in points (close enough for layout; bold is estimated from regular).
pub fn text_width(text: &str, size: f32, font: Font) -> f32 {
    let units: f32 = text
        .chars()
        .map(|c| match font {
            Font::Mono => 600.0,
            _ => {
                let code = c as u32;
                if (32..=126).contains(&code) {
                    HELVETICA[(code - 32) as usize] as f32
                } else {
                    556.0
                }
            }
        })
        .sum();
    let factor = if font == Font::Bold { 1.06 } else { 1.0 };
    units * size / 1000.0 * factor
}

/// `text` shortened with "…" so it fits in `width` points.
pub fn fit_text(text: &str, width: f32, size: f32, font: Font) -> String {
    if text_width(text, size, font) <= width {
        return text.to_owned();
    }
    let mut result: String = text.to_owned();
    while !result.is_empty() && text_width(&format!("{result}…"), size, font) > width {
        result.pop();
    }
    format!("{result}…")
}

/// Splits `text` into lines no wider than `width` points, breaking at spaces where possible.
pub fn wrap_text(text: &str, width: f32, size: f32, font: Font) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let candidate = if line.is_empty() {
            word.to_owned()
        } else {
            format!("{line} {word}")
        };
        if text_width(&candidate, size, font) <= width || line.is_empty() {
            line = candidate;
            // A single word longer than the line is cut into pieces.
            while text_width(&line, size, font) > width && line.chars().count() > 1 {
                let mut head = String::new();
                for c in line.chars() {
                    if text_width(&format!("{head}{c}"), size, font) > width {
                        break;
                    }
                    head.push(c);
                }
                if head.is_empty() {
                    break;
                }
                line = line[head.len()..].to_owned();
                lines.push(head);
            }
        } else {
            lines.push(std::mem::take(&mut line));
            line = word.to_owned();
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_well_formed_pdf() -> Result<()> {
        let mut document = PdfDocument::new();
        document.add_page();
        document.text(50.0, 800.0, 12.0, Font::Bold, "Hülse (10mm) \\ ×2 → x");
        document.line(50.0, 790.0, 545.0, 790.0, 0.5, 0.0);
        let image = document.add_image(2, 1, &[255, 0, 0, 255, 0, 0, 255, 0]);
        document.image(image, 50.0, 600.0, 100.0, 50.0);
        document.add_page();
        document.text_on(0, 50.0, 30.0, 8.0, Font::Regular, "Page 1 of 2");
        let bytes = document.to_bytes()?;
        let text = String::from_utf8_lossy(&bytes);
        assert!(bytes.starts_with(b"%PDF-1.4"));
        assert!(text.contains("/Count 2"));
        assert!(text.contains("(H\\374lse \\(10mm\\) \\\\ \\3272 ? x) Tj"));
        assert!(text.contains("Page 1 of 2"));
        assert!(text.trim_end().ends_with("%%EOF"));
        // Every xref offset points at the start of its object.
        let xref = text.rfind("xref\n").unwrap();
        for (index, line) in text[xref..].lines().skip(3).take(5).enumerate() {
            let offset: usize = line[..10].parse()?;
            assert!(bytes[offset..].starts_with(format!("{} 0 obj", index + 1).as_bytes()));
        }
        Ok(())
    }

    #[test]
    fn fits_and_wraps_text() {
        let long = "a".repeat(200);
        assert!(text_width(&fit_text(&long, 100.0, 10.0, Font::Regular), 10.0, Font::Regular) <= 100.0 + 6.0);
        assert_eq!(fit_text("short", 100.0, 10.0, Font::Regular), "short");
        let lines = wrap_text("one two three four five six seven", 60.0, 10.0, Font::Regular);
        assert!(lines.len() > 1);
        assert!(lines.iter().all(|line| text_width(line, 10.0, Font::Regular) <= 60.0));
        assert_eq!(wrap_text("", 60.0, 10.0, Font::Regular), vec![String::new()]);
    }
}
