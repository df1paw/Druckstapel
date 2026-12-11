//! Seitenanalyse über ein grobes Rasterbild: Leerseiten erkennen und den
//! bedruckten Bereich bestimmen (für das automatische Zuschneiden).

use druckstapel_core::geometry::{Affine, MM};
use druckstapel_core::pdf::PageInfo;

use crate::render::Rasterizer;

const DPI: f32 = 40.0;

#[derive(Debug, Clone, Copy)]
pub struct PageAnalysis {
    pub blank: bool,
    /// Bedruckter Bereich in Seitenkoordinaten inkl. kleinem Rand
    pub content: Option<[f64; 4]>,
}

/// Ein Pixel gilt als bedruckt, wenn ein Farbkanal deutlich unter Weiß liegt.
fn inked(px: &[u8]) -> bool {
    px[0].min(px[1]).min(px[2]) < 235
}

pub fn analyze(r: &Rasterizer, idx: usize, info: &PageInfo) -> PageAnalysis {
    let img = r.render_dpi(idx, DPI);
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return PageAnalysis {
            blank: true,
            content: None,
        };
    }
    // 1,5 % Rand ignorieren (Scannerkanten, Schnittmarken)
    let bx = (w as f64 * 0.015) as usize;
    let by = (h as f64 * 0.015) as usize;
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    let mut count = 0usize;
    for y in by..h.saturating_sub(by) {
        let row = &img.pixels[y * w * 4..(y + 1) * w * 4];
        for x in bx..w.saturating_sub(bx) {
            if inked(&row[x * 4..x * 4 + 4]) {
                count += 1;
                x0 = x0.min(x);
                x1 = x1.max(x);
                y0 = y0.min(y);
                y1 = y1.max(y);
            }
        }
    }
    let total = w * h;
    // weniger als 0,02 % bedruckt → leer (Staub, Kompressionsartefakte)
    let blank = count * 5000 < total;
    if blank || x1 < x0 {
        return PageAnalysis {
            blank,
            content: None,
        };
    }
    let scale = DPI as f64 / 72.0;
    let [bx0, by0, bx1, by1] = info.bbox;
    let (bw, bh) = (bx1 - bx0, by1 - by0);
    let (rot, _dw, dh) = Affine::rotate_box_cw(info.rotate, bw, bh);
    let Some(disp_to_page) = Affine::translate(-bx0, -by0).then(rot).invert() else {
        return PageAnalysis {
            blank,
            content: None,
        };
    };
    let pad = 4.0 * MM;
    // Pixel (oben links) → Anzeige-Punkte (unten links)
    let d = [
        x0 as f64 / scale - pad,
        dh - (y1 + 1) as f64 / scale - pad,
        (x1 + 1) as f64 / scale + pad,
        dh - y0 as f64 / scale + pad,
    ];
    let mut c = disp_to_page.map_rect(d);
    // nicht über die Seite hinaus
    c[0] = c[0].max(bx0);
    c[1] = c[1].max(by0);
    c[2] = c[2].min(bx1);
    c[3] = c[3].min(by1);
    // Zuschnitt nur, wenn er spürbar etwas bringt (> 5 % Fläche)
    let area = (c[2] - c[0]) * (c[3] - c[1]);
    let content = (area < bw * bh * 0.95).then_some(c);
    PageAnalysis { blank, content }
}

#[cfg(test)]
mod tests {
    use super::*;
    use druckstapel_core::calibration::{build_test, CalibrationTest};
    use druckstapel_core::pdf::SourceDoc;
    use druckstapel_core::Paper;

    #[test]
    fn detects_content_and_blank() {
        let job = build_test(CalibrationTest::ManualPortrait, Paper::A4).unwrap();
        let doc = SourceDoc::load_mem(&job.passes[0]).unwrap();
        let r = Rasterizer::new(job.passes[0].clone()).unwrap();
        let a = analyze(&r, 0, &doc.pages[0]);
        assert!(!a.blank);

        // leeres Blatt
        let sources: Vec<std::sync::Arc<SourceDoc>> = vec![];
        let mut c = druckstapel_core::pdf::Composer::new(&sources);
        c.push_raw_page(595.0, 842.0, vec![], Default::default(), None)
            .unwrap();
        let pdf = c.finish().unwrap();
        let doc = SourceDoc::load_mem(&pdf).unwrap();
        let r = Rasterizer::new(pdf).unwrap();
        assert!(analyze(&r, 0, &doc.pages[0]).blank);
    }
}
