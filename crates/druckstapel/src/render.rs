//! Rastern von PDF-Seiten mit hayro (reines Rust, keine nativen Bibliotheken).

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{render, PixmapSettings, RenderCache, RenderSettings};

/// RGBA-Bild (nicht vormultipliziert, deckend auf weißem Grund)
pub struct Rgba {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

pub struct Rasterizer {
    pdf: Pdf,
}

impl Rasterizer {
    pub fn new(bytes: Vec<u8>) -> anyhow::Result<Self> {
        let pdf = Pdf::new(bytes).map_err(|e| anyhow::anyhow!("PDF nicht lesbar: {e:?}"))?;
        Ok(Self { pdf })
    }

    pub fn page_count(&self) -> usize {
        self.pdf.pages().len()
    }

    /// Seitengröße in Punkten (nach /Rotate)
    pub fn page_size(&self, idx: usize) -> (f32, f32) {
        self.pdf.pages()[idx].render_dimensions()
    }

    /// Rendert Seite `idx` so, dass die längere Kante `max_px` Pixel hat.
    pub fn render_fit(&self, idx: usize, max_px: u32) -> Rgba {
        let (w, h) = self.page_size(idx);
        let scale = max_px as f32 / w.max(h).max(1.0);
        self.render_scale(idx, scale)
    }

    pub fn render_dpi(&self, idx: usize, dpi: f32) -> Rgba {
        self.render_scale(idx, dpi / 72.0)
    }

    pub fn render_scale(&self, idx: usize, scale: f32) -> Rgba {
        let page = &self.pdf.pages()[idx];
        let cache = RenderCache::new();
        let pix = render(
            page,
            &cache,
            &InterpreterSettings::default(),
            &RenderSettings::default(),
            &PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                bg_color: WHITE,
            },
        );
        let width = pix.width() as usize;
        let height = pix.height() as usize;
        // Weißer Hintergrund → Alpha ist 255, vormultipliziert = gerade
        let mut pixels = pix.data_as_u8_slice().to_vec();
        for px in pixels.chunks_exact_mut(4) {
            px[3] = 255;
        }
        Rgba {
            width,
            height,
            pixels,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use druckstapel_core::calibration::{build_test, CalibrationTest};
    use druckstapel_core::Paper;

    #[test]
    fn renders_calibration_page() {
        let job = build_test(CalibrationTest::ManualPortrait, Paper::A4).unwrap();
        let r = Rasterizer::new(job.passes[0].clone()).unwrap();
        assert_eq!(r.page_count(), 2);
        let img = r.render_fit(0, 300);
        assert_eq!(img.height, 300);
        assert_eq!(img.pixels.len(), img.width * img.height * 4);
        let dark = img.pixels.chunks_exact(4).filter(|p| p[0] < 50).count();
        assert!(
            dark > 500,
            "Pfeil/Text sollte schwarze Pixel erzeugen ({dark})"
        );
    }
}
