use super::{Image, Label};
use freetype::{Face, Library, RenderMode, face::LoadFlag};
use std::{cell::RefCell, io, process::Command, rc::Rc};

// A FreeType face, hinted lightly as fontconfig's hintstyle slight does.
pub struct Font {
    face: RefCell<Face>,
    bold: Option<Box<Font>>,
}

// A rendered glyph: its coverage, `width` pixels a row, and where its top left goes.
pub(super) struct Glyph {
    pub left: i64,
    pub top: i64,
    pub width: usize,
    pub coverage: Vec<u8>,
}

impl Font {
    fn from_bytes(data: Vec<u8>, index: usize) -> Option<Font> {
        let library = Library::init().ok()?;
        let face = library
            .new_memory_face(Rc::new(data), index as isize)
            .ok()?;
        Some(Font {
            face: RefCell::new(face),
            bold: None,
        })
    }

    // This face, with `bold` for the leading characters a label marks bold.
    pub(super) fn with_bold(self, bold: Option<Font>) -> Font {
        Font {
            bold: bold.map(Box::new),
            ..self
        }
    }

    fn sized(&self, px: f64) -> std::cell::RefMut<'_, Face> {
        let face = self.face.borrow_mut();
        let _ = face.set_char_size((px * 64.).round() as isize, 0, 72, 72);
        face
    }

    pub(super) fn has_glyph(&self, character: char) -> bool {
        self.face
            .borrow()
            .get_char_index(character as usize)
            .is_some_and(|index| index != 0)
    }

    // The advance at `size` points, rounded to a whole point so glyphs land on
    // whole pixels at whole scales, as Pango does when it hints.
    pub(super) fn advance(&self, character: char, size: f64) -> f64 {
        let face = self.sized(size);
        if face
            .load_char(character as usize, LoadFlag::NO_HINTING)
            .is_err()
        {
            return 0.;
        }
        (face.glyph().linear_hori_advance() as f64 / 65536.).round()
    }

    // Ascent and descent at `px`, both positive.
    pub(super) fn line(&self, px: f32) -> (f32, f32) {
        let face = self.sized(f64::from(px));
        match face.size_metrics() {
            Some(metrics) => (
                metrics.ascender as f32 / 64.,
                -(metrics.descender as f32) / 64.,
            ),
            None => (px * 0.8, px * 0.2),
        }
    }

    // `character` hinted at `px`, with its origin at pixel `pen` on the `baseline` row.
    pub(super) fn glyph(&self, character: char, px: f32, pen: i64, baseline: i64) -> Option<Glyph> {
        let face = self.sized(f64::from(px));
        face.load_char(character as usize, LoadFlag::TARGET_LIGHT)
            .ok()?;
        let slot = face.glyph();
        slot.render_glyph(RenderMode::Light).ok()?;
        let bitmap = slot.bitmap();
        let (width, rows, pitch) = (
            bitmap.width().max(0) as usize,
            bitmap.rows().max(0) as usize,
            bitmap.pitch().unsigned_abs() as usize,
        );
        let buffer = bitmap.buffer();
        let mut coverage = Vec::with_capacity(width * rows);
        for row in 0..rows {
            coverage.extend_from_slice(&buffer[row * pitch..row * pitch + width]);
        }
        Some(Glyph {
            left: pen + i64::from(slot.bitmap_left()),
            top: baseline - i64::from(slot.bitmap_top()),
            width,
            coverage,
        })
    }
}

// A semibold face of the same family, or the nearest heavier one fontconfig has.
pub(super) fn load_bold_font(pattern: &str) -> Option<Font> {
    load_font(&bold_pattern(pattern)).ok()
}

// The bold face of the same family, for the project name at the start of a label.
pub(super) fn load_label_bold_font(pattern: &str) -> Option<Font> {
    let family = pattern.split(':').next().unwrap_or_default();
    load_font(&format!("{family}:weight=bold")).ok()
}

fn bold_pattern(pattern: &str) -> String {
    let family = pattern.split(':').next().unwrap_or_default();
    format!("{family}:weight=semibold")
}

// The font fontconfig picks for `pattern`, from one `fc-match` call.
pub(super) fn load_font(pattern: &str) -> io::Result<Font> {
    let output = Command::new("fc-match")
        .args(["--format", "%{file}\n%{index}", pattern])
        .output()
        .map_err(|error| io::Error::other(format!("fc-match: {error}")))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let (file, index) = text.split_once('\n').unwrap_or((text.as_ref(), "0"));
    let bytes =
        std::fs::read(file).map_err(|error| io::Error::other(format!("font {file:?}: {error}")))?;
    // The high bits of a fontconfig index name a variable font instance.
    let index = index.trim().parse::<u32>().unwrap_or(0) & 0xffff;
    Font::from_bytes(bytes, index as usize)
        .ok_or_else(|| io::Error::other(format!("font {file:?}: not a font FreeType reads")))
}

// Width in points of `text` at `size` points. No shaping: one glyph per character.
pub(super) fn text_width(font: &Font, text: &str, size: f64) -> f64 {
    text.chars().map(|c| font.advance(c, size)).sum()
}

// Blend glyph `coverage`, `width` pixels a row, over the image in `color`.
pub(super) fn blend(
    image: &mut Image,
    left: i64,
    top: i64,
    width: usize,
    coverage: &[u8],
    color: [u8; 4],
) {
    if width == 0 {
        return;
    }
    for (row, line) in coverage.chunks(width).enumerate() {
        for (column, &cover) in line.iter().enumerate() {
            let (x, y) = (left + column as i64, top + row as i64);
            if cover == 0 || x < 0 || y < 0 || x >= image.width as i64 || y >= image.height as i64 {
                continue;
            }
            let alpha = f64::from(cover) / 255. * f64::from(color[3]) / 255.;
            let at = (y as usize * image.width + x as usize) * 4;
            // The color has straight alpha; the image is premultiplied.
            let over = [color[0], color[1], color[2], 255];
            for (pixel, over) in image.rgba[at..at + 4].iter_mut().zip(over) {
                *pixel = (f64::from(over) * alpha + f64::from(*pixel) * (1. - alpha)).round() as u8;
            }
        }
    }
}

// Draw the labels over the image, vertically centered.
pub(super) fn draw_labels(image: &mut Image, labels: &[Label], scale: f64, size: f64, font: &Font) {
    let px = (size * scale) as f32;
    let (ascent, descent) = font.line(px);
    let baseline = ((image.height as f32 + ascent - descent) / 2.).round() as i64;
    for label in labels {
        let mut pen = label.x * scale;
        for (index, character) in label.text.chars().enumerate() {
            let face = match &font.bold {
                Some(bold) if index < label.bold => bold,
                _ => font,
            };
            if let Some(glyph) = face.glyph(character, px, pen.round() as i64, baseline) {
                blend(
                    image,
                    glyph.left,
                    glyph.top,
                    glyph.width,
                    &glyph.coverage,
                    label.color,
                );
            }
            pen += font.advance(character, size) * scale;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{CHIP_FONT, Mode, Model, render};

    #[test]
    fn should_blend_the_color_by_coverage_when_drawing_a_glyph() {
        let mut image = Image::new(2, 1);
        image.rgba.copy_from_slice(&[10, 20, 30, 255, 0, 0, 0, 0]);
        blend(&mut image, 0, 0, 2, &[255, 255], [200, 100, 50, 255]);
        assert_eq!(image.pixel(0, 0), [200, 100, 50, 255]);
        assert_eq!(image.pixel(1, 0), [200, 100, 50, 255]);
        let mut image = Image::new(1, 1);
        image.rgba.copy_from_slice(&[0, 0, 0, 255]);
        // 40% text over black is 40% of the color and stays opaque
        blend(&mut image, 0, 0, 1, &[255], [200, 100, 50, 102]);
        assert_eq!(image.pixel(0, 0), [80, 40, 20, 255]);
    }

    #[test]
    fn should_keep_the_family_and_replace_the_weight_when_matching_the_bold_face() {
        for (pattern, bold) in [
            ("sans-serif", "sans-serif:weight=semibold"),
            ("JetBrains Mono", "JetBrains Mono:weight=semibold"),
            ("JetBrains Mono:medium", "JetBrains Mono:weight=semibold"),
        ] {
            assert_eq!(bold_pattern(pattern), bold);
        }
    }

    #[test]
    fn should_clip_when_a_glyph_hangs_off_the_image() {
        let mut image = Image::new(2, 2);
        blend(&mut image, -1, -1, 2, &[255; 4], [255, 255, 255, 255]);
        assert_eq!(image.pixel(0, 0), [255; 4]);
        assert_eq!(image.pixel(1, 0), [0; 4]);
        blend(&mut image, 1, 1, 2, &[255; 4], [255, 255, 255, 255]);
        assert_eq!(image.pixel(1, 1), [255; 4]);
        blend(&mut image, 5, 5, 0, &[], [255; 4]);
        blend(&mut image, 5, -9, 2, &[255; 4], [255; 4]);
        assert_eq!(image.pixel(0, 1), [0; 4]);
    }

    #[test]
    fn should_measure_and_draw_labels_when_fontconfig_has_a_font() {
        let font = match load_font("sans-serif") {
            Ok(font) => font,
            Err(error) => {
                eprintln!("skipped: {error}");
                return;
            }
        };
        let (short, long) = (
            text_width(&font, "ab", CHIP_FONT),
            text_width(&font, "abcdefghij", CHIP_FONT),
        );
        assert!(short > 0. && long > short * 3., "{short} {long}");
        assert_eq!(text_width(&font, "", CHIP_FONT), 0.);
        // twice the size, twice the width
        let double = text_width(&font, "abcdefghij", 2. * CHIP_FONT);
        assert!((double - 2. * long).abs() <= 10., "{double} {long}");
        let mut frame = render(
            &Model {
                up: false,
                sessions: vec![],
            },
            Mode::Chips,
            2.,
            &|text| text_width(&font, text, CHIP_FONT),
        );
        let plain = frame.image.clone();
        draw_labels(
            &mut frame.image,
            &frame.labels,
            frame.scale,
            CHIP_FONT,
            &font,
        );
        assert_ne!(frame.image, plain);
        // the text stays inside the chip: the corner and the border rows are untouched
        assert_eq!(frame.image.pixel(0, 0), [0, 0, 0, 0]);
        let width = frame.image.width;
        assert_eq!(frame.image.rgba[..width * 4], plain.rgba[..width * 4]);
    }
}
