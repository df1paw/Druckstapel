//! PDF-Ein- und Ausgabe: Quelldokumente laden und Seiten als Form-XObjects
//! auf neue Blätter setzen. Text und Vektorgrafik bleiben dabei erhalten.

use std::collections::HashMap;
use std::sync::Arc;

use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};

use crate::effects::{empty_form, punch_marks, sheet_overlay, Effects, Mark, PunchMarks};
use crate::geometry::{fmt_num, Affine, Rect};
use crate::layout::PageItem;
use crate::text::{font_resources, pdf_string, FONT_REGULAR};
use crate::Error;

/// Begrenzung gegen „Dekompressionsbomben“ (pro Seite).
const MAX_PAGE_CONTENT: usize = 512 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct PageInfo {
    pub id: ObjectId,
    /// Sichtbarer Bereich (CropBox ∩ MediaBox) im Seitenkoordinatensystem
    pub bbox: [f64; 4],
    /// /Rotate, normiert auf 0/90/180/270
    pub rotate: i64,
}

impl PageInfo {
    /// Darstellungsgröße (nach /Rotate)
    pub fn display_size(&self) -> (f64, f64) {
        let w = self.bbox[2] - self.bbox[0];
        let h = self.bbox[3] - self.bbox[1];
        if self.rotate % 180 == 0 {
            (w, h)
        } else {
            (h, w)
        }
    }
}

/// Ein geladenes Quell-PDF (z. B. ein abgefangener Druckauftrag).
#[derive(Debug)]
pub struct SourceDoc {
    pub doc: Document,
    pub pages: Vec<PageInfo>,
}

impl SourceDoc {
    pub fn load_mem(bytes: &[u8]) -> Result<Self, Error> {
        let doc = Document::load_mem(bytes)?;
        Self::from_document(doc)
    }

    pub fn load(path: &std::path::Path) -> Result<Self, Error> {
        let bytes = std::fs::read(path)?;
        Self::load_mem(&bytes)
    }

    pub fn from_document(doc: Document) -> Result<Self, Error> {
        let mut pages = Vec::new();
        for (_, id) in doc.get_pages() {
            let media = inherited(&doc, id, b"MediaBox")
                .and_then(|o| rect_of(&doc, &o))
                .unwrap_or([0.0, 0.0, 595.276, 841.89]);
            let crop = inherited(&doc, id, b"CropBox")
                .and_then(|o| rect_of(&doc, &o))
                .map(|c| intersect(c, media))
                .unwrap_or(media);
            let rotate = inherited(&doc, id, b"Rotate")
                .and_then(|o| o.as_i64().ok())
                .unwrap_or(0)
                .rem_euclid(360);
            let rotate = (rotate / 90) * 90;
            pages.push(PageInfo {
                id,
                bbox: crop,
                rotate,
            });
        }
        if pages.is_empty() {
            return Err(Error::Invalid("PDF enthält keine Seiten".into()));
        }
        Ok(Self { doc, pages })
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }
}

fn intersect(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let r = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    if r[2] > r[0] && r[3] > r[1] {
        r
    } else {
        b
    }
}

fn rect_of(doc: &Document, o: &Object) -> Option<[f64; 4]> {
    let o = deref(doc, o)?;
    let arr = o.as_array().ok()?;
    if arr.len() != 4 {
        return None;
    }
    let mut v = [0.0; 4];
    for (i, item) in arr.iter().enumerate() {
        v[i] = deref(doc, item)?.as_float_f64().ok()?;
    }
    Some([
        v[0].min(v[2]),
        v[1].min(v[3]),
        v[0].max(v[2]),
        v[1].max(v[3]),
    ])
}

fn deref<'a>(doc: &'a Document, o: &'a Object) -> Option<&'a Object> {
    doc.dereference(o).ok().map(|(_, o)| o)
}

/// Liest ein (ggf. vom Seitenbaum geerbtes) Attribut einer Seite.
fn inherited(doc: &Document, page: ObjectId, key: &[u8]) -> Option<Object> {
    let mut current = doc.get_dictionary(page).ok()?;
    for _ in 0..64 {
        if let Ok(v) = current.get(key) {
            return Some(v.clone());
        }
        let parent = current.get(b"Parent").ok()?.as_reference().ok()?;
        current = doc.get_dictionary(parent).ok()?;
    }
    None
}

/// Verweis auf eine Quellseite: (Dokumentindex, Seitenindex)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageRef {
    pub doc: usize,
    pub page: usize,
}

/// Eine Seite auf einem Ausgabeblatt.
#[derive(Debug, Clone)]
pub struct Placement {
    pub page: PageRef,
    /// Ziel-Zelle auf dem Blatt
    pub cell: Rect,
    /// Seite in der Zelle zusätzlich drehen (im Uhrzeigersinn, 0/90/180/270)
    pub extra_rotate: i64,
    /// Nicht vergrößern (nur verkleinern)
    pub no_upscale: bool,
    /// Zuschnitt in Seitenkoordinaten
    pub crop: Option<[f64; 4]>,
    /// Briefpapier-Seite, die darunter gelegt wird
    pub underlay: Option<PageRef>,
    pub marks: Vec<Mark>,
}

impl Placement {
    pub fn from_item(item: &PageItem, cell: Rect, no_upscale: bool) -> Self {
        Self {
            page: item.page,
            cell,
            extra_rotate: item.rotate,
            no_upscale,
            crop: item.crop,
            underlay: None,
            marks: item.marks.clone(),
        }
    }
}

/// Eine bedruckte Blattseite.
#[derive(Debug, Clone)]
pub struct SheetSide {
    pub width: f64,
    pub height: f64,
    pub placements: Vec<Placement>,
    /// Dünne Rahmen um die Zellen
    pub frames: bool,
    /// Lochmarken (Art, am linken Rand?)
    pub punch: Option<(PunchMarks, bool)>,
}

impl SheetSide {
    pub fn blank(width: f64, height: f64) -> Self {
        Self {
            width,
            height,
            placements: vec![],
            frames: false,
            punch: None,
        }
    }
}

/// Berechnet, wie eine Quellseite (bzw. ihr Zuschnitt) in eine Zelle eingepasst wird.
pub fn placement_matrix(info: &PageInfo, p: &Placement) -> Affine {
    let [x0, y0, x1, y1] = p.crop.unwrap_or(info.bbox);
    let (bw, bh) = (x1 - x0, y1 - y0);
    let (rot, rw, rh) = Affine::rotate_box_cw(info.rotate + p.extra_rotate, bw, bh);
    let mut s = (p.cell.w / rw).min(p.cell.h / rh);
    if p.no_upscale {
        s = s.min(1.0);
    }
    let tx = p.cell.x + (p.cell.w - rw * s) / 2.0;
    let ty = p.cell.y + (p.cell.h - rh * s) / 2.0;
    Affine::translate(-x0, -y0)
        .then(rot)
        .then(Affine::scale(s))
        .then(Affine::translate(tx, ty))
}

/// Baut ein neues PDF aus Blattseiten zusammen.
pub struct Composer<'a> {
    sources: &'a [Arc<SourceDoc>],
    out: Document,
    pages_id: ObjectId,
    kids: Vec<Object>,
    /// (Quelldokument, alte ID) -> neue ID
    copied: HashMap<(usize, ObjectId), ObjectId>,
    xobjects: HashMap<PageRef, ObjectId>,
    strip_images: bool,
}

impl<'a> Composer<'a> {
    pub fn new(sources: &'a [Arc<SourceDoc>]) -> Self {
        let mut out = Document::with_version("1.7");
        let pages_id = out.new_object_id();
        Self {
            sources,
            out,
            pages_id,
            kids: vec![],
            copied: HashMap::new(),
            xobjects: HashMap::new(),
            strip_images: false,
        }
    }

    /// Bilder beim Kopieren durch leere Objekte ersetzen („nur Text“).
    pub fn set_strip_images(&mut self, on: bool) {
        self.strip_images = on;
    }

    fn page_info(&self, r: PageRef) -> Result<PageInfo, Error> {
        self.sources
            .get(r.doc)
            .and_then(|s| s.pages.get(r.page))
            .cloned()
            .ok_or_else(|| Error::Invalid("ungültiger Seitenverweis".into()))
    }

    /// Fügt eine Blattseite an. `rotate180` dreht die ganze Seite (für Rückseiten).
    pub fn add_side(
        &mut self,
        side: &SheetSide,
        rotate180: bool,
        effects: &Effects,
    ) -> Result<(), Error> {
        let mut c: Vec<u8> = Vec::new();
        let mut xobj_dict = Dictionary::new();
        if effects.grayscale {
            // Deckend weißer Hintergrund: der Mischmodus braucht einen Untergrund
            c.extend(
                format!(
                    "q 1 g 0 0 {} {} re f Q\n",
                    fmt_num(side.width),
                    fmt_num(side.height)
                )
                .as_bytes(),
            );
        }
        if rotate180 {
            c.extend(
                format!(
                    "q -1 0 0 -1 {} {} cm\n",
                    fmt_num(side.width),
                    fmt_num(side.height)
                )
                .as_bytes(),
            );
        }
        for (i, p) in side.placements.iter().enumerate() {
            let info = self.page_info(p.page)?;
            let m = placement_matrix(&info, p);
            let visible = m.map_rect(p.crop.unwrap_or(info.bbox));
            c.extend(b"q\n");
            if p.crop.is_some() || p.underlay.is_some() {
                c.extend(
                    format!(
                        "{} {} {} {} re W n\n",
                        fmt_num(visible[0]),
                        fmt_num(visible[1]),
                        fmt_num(visible[2] - visible[0]),
                        fmt_num(visible[3] - visible[1])
                    )
                    .as_bytes(),
                );
            }
            if let Some(u) = p.underlay {
                let uinfo = self.page_info(u)?;
                let full = m.map_rect(info.bbox);
                let up = Placement {
                    page: u,
                    cell: Rect::new(full[0], full[1], full[2] - full[0], full[3] - full[1]),
                    extra_rotate: p.extra_rotate,
                    no_upscale: false,
                    crop: None,
                    underlay: None,
                    marks: vec![],
                };
                let um = placement_matrix(&uinfo, &up);
                let uxo = self.xobject_for(u)?;
                let uname = format!("U{i}");
                xobj_dict.set(uname.as_bytes(), Object::Reference(uxo));
                c.extend(format!("q {} cm /{} Do Q\n", um.to_pdf(), uname).as_bytes());
            }
            let xo = self.xobject_for(p.page)?;
            let name = format!("P{i}");
            xobj_dict.set(name.as_bytes(), Object::Reference(xo));
            c.extend(format!("q {} cm /{} Do Q\n", m.to_pdf(), name).as_bytes());
            if !p.marks.is_empty() {
                c.extend(marks_content(&info, &m, &p.marks));
            }
            c.extend(b"Q\n");
        }
        if side.frames {
            c.extend(b"q 0.5 G 0.3 w\n");
            for p in &side.placements {
                let r = p.cell;
                c.extend(
                    format!(
                        "{} {} {} {} re S\n",
                        fmt_num(r.x),
                        fmt_num(r.y),
                        fmt_num(r.w),
                        fmt_num(r.h)
                    )
                    .as_bytes(),
                );
            }
            c.extend(b"Q\n");
        }
        let (overlay, gstates) = sheet_overlay(effects, side.width, side.height);
        c.extend(overlay);
        if let Some((kind, left)) = side.punch {
            c.extend(punch_marks(kind, left, side.width, side.height));
        }
        if rotate180 {
            c.extend(b"Q\n");
        }
        self.push_page(
            side.width,
            side.height,
            c,
            xobj_dict,
            Some(font_resources()),
            gstates,
        )
    }

    /// Fügt eine Seite mit eigenem Inhaltsstrom an (z. B. Kalibrierseiten).
    pub fn push_raw_page(
        &mut self,
        width: f64,
        height: f64,
        content: Vec<u8>,
        xobjects: Dictionary,
        fonts: Option<Dictionary>,
    ) -> Result<(), Error> {
        self.push_page(width, height, content, xobjects, fonts, Dictionary::new())
    }

    fn push_page(
        &mut self,
        width: f64,
        height: f64,
        content: Vec<u8>,
        xobjects: Dictionary,
        fonts: Option<Dictionary>,
        gstates: Dictionary,
    ) -> Result<(), Error> {
        let mut stream = Stream::new(Dictionary::new(), content);
        let _ = stream.compress();
        let content_id = self.out.add_object(stream);
        let mut resources = dictionary! { "XObject" => xobjects };
        if let Some(f) = fonts {
            resources.set("Font", f);
        }
        if !gstates.is_empty() {
            resources.set("ExtGState", gstates);
        }
        let page = dictionary! {
            "Type" => "Page",
            "Parent" => self.pages_id,
            "MediaBox" => vec![0.into(), 0.into(), Object::Real(width), Object::Real(height)],
            "Resources" => resources,
            "Contents" => content_id,
        };
        let id = self.out.add_object(page);
        self.kids.push(id.into());
        Ok(())
    }

    pub fn add_object<T: Into<Object>>(&mut self, o: T) -> ObjectId {
        self.out.add_object(o)
    }

    fn xobject_for(&mut self, r: PageRef) -> Result<ObjectId, Error> {
        if let Some(id) = self.xobjects.get(&r) {
            return Ok(*id);
        }
        let src = self.sources[r.doc].clone();
        let info = &src.pages[r.page];
        let content = src
            .doc
            .get_page_content_with_limit(info.id, MAX_PAGE_CONTENT)
            .map_err(Error::Pdf)?;
        let mut dict = dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "FormType" => 1,
            "BBox" => info.bbox.iter().map(|v| Object::Real(*v)).collect::<Vec<_>>(),
        };
        if let Some(res) = inherited(&src.doc, info.id, b"Resources") {
            let copied = self.deep_copy(r.doc, &src.doc, &res, 0)?;
            dict.set("Resources", copied);
        }
        if let Ok(page_dict) = src.doc.get_dictionary(info.id) {
            if let Ok(group) = page_dict.get(b"Group") {
                let g = self.deep_copy(r.doc, &src.doc, group, 0)?;
                dict.set("Group", g);
            }
        }
        let mut stream = Stream::new(dict, content);
        let _ = stream.compress();
        let id = self.out.add_object(stream);
        self.xobjects.insert(r, id);
        Ok(id)
    }

    /// Kopiert ein Objekt mitsamt allen referenzierten Objekten ins Ausgabedokument.
    fn deep_copy(
        &mut self,
        doc_idx: usize,
        src: &Document,
        obj: &Object,
        depth: usize,
    ) -> Result<Object, Error> {
        if depth > 256 {
            return Err(Error::Invalid("PDF-Struktur zu tief verschachtelt".into()));
        }
        Ok(match obj {
            Object::Reference(id) => {
                if let Some(new) = self.copied.get(&(doc_idx, *id)) {
                    return Ok(Object::Reference(*new));
                }
                let new_id = self.out.new_object_id();
                self.copied.insert((doc_idx, *id), new_id);
                let target = src.get_object(*id).cloned().unwrap_or(Object::Null);
                let copied = self.deep_copy(doc_idx, src, &target, depth + 1)?;
                self.out.objects.insert(new_id, copied);
                Object::Reference(new_id)
            }
            Object::Array(a) => Object::Array(
                a.iter()
                    .map(|o| self.deep_copy(doc_idx, src, o, depth + 1))
                    .collect::<Result<_, _>>()?,
            ),
            Object::Dictionary(d) => Object::Dictionary(self.copy_dict(doc_idx, src, d, depth)?),
            Object::Stream(s)
                if self.strip_images
                    && s.dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok())
                        == Some(b"Image".as_slice()) =>
            {
                Object::Stream(empty_form())
            }
            Object::Stream(s) => {
                let dict = self.copy_dict(doc_idx, src, &s.dict, depth)?;
                let mut ns = Stream::new(dict, s.content.clone());
                ns.allows_compression = s.allows_compression;
                ns.start_position = None;
                Object::Stream(ns)
            }
            other => other.clone(),
        })
    }

    fn copy_dict(
        &mut self,
        doc_idx: usize,
        src: &Document,
        d: &Dictionary,
        depth: usize,
    ) -> Result<Dictionary, Error> {
        let mut nd = Dictionary::new();
        for (k, v) in d.iter() {
            // Rückverweise in den Seitenbaum nicht mitkopieren
            if k.as_slice() == b"Parent" || k.as_slice() == b"P" {
                continue;
            }
            nd.set(k.clone(), self.deep_copy(doc_idx, src, v, depth + 1)?);
        }
        Ok(nd)
    }

    pub fn page_count(&self) -> usize {
        self.kids.len()
    }

    pub fn finish(mut self) -> Result<Vec<u8>, Error> {
        let count = self.kids.len() as i64;
        let pages = dictionary! {
            "Type" => "Pages",
            "Kids" => self.kids,
            "Count" => count,
        };
        self.out
            .objects
            .insert(self.pages_id, Object::Dictionary(pages));
        let catalog = self.out.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => self.pages_id,
        });
        self.out.trailer.set("Root", catalog);
        let info = self.out.add_object(dictionary! {
            "Producer" => Object::string_literal("Druckstapel"),
        });
        self.out.trailer.set("Info", info);
        let mut buf = Vec::new();
        self.out.save_to(&mut buf)?;
        Ok(buf)
    }
}

/// Markierungen einer Seite als Inhaltsstrom (in Blattkoordinaten).
fn marks_content(info: &PageInfo, m: &Affine, marks: &[Mark]) -> Vec<u8> {
    let [x0, y0, x1, y1] = info.bbox;
    let (bw, bh) = (x1 - x0, y1 - y0);
    let (rot, dw, dh) = Affine::rotate_box_cw(info.rotate, bw, bh);
    // Anzeige-Koordinaten (Punkt, Ursprung unten links) → Seitenkoordinaten → Blatt
    let Some(display_to_page) = Affine::translate(-x0, -y0).then(rot).invert() else {
        return vec![];
    };
    let t = display_to_page.then(*m);
    let mut c = format!("q {} cm 1 J 1 j\n", t.to_pdf()).into_bytes();
    let pt = |p: [f32; 2]| (p[0] as f64 * dw, (1.0 - p[1] as f64) * dh);
    for mk in marks {
        match mk {
            Mark::Ink {
                points,
                width,
                color,
            } if points.len() > 1 => {
                c.extend(
                    format!(
                        "{} {} {} RG {} w\n",
                        color[0],
                        color[1],
                        color[2],
                        fmt_num(*width as f64)
                    )
                    .as_bytes(),
                );
                for (i, p) in points.iter().enumerate() {
                    let (x, y) = pt(*p);
                    c.extend(
                        format!(
                            "{} {} {}\n",
                            fmt_num(x),
                            fmt_num(y),
                            if i == 0 { "m" } else { "l" }
                        )
                        .as_bytes(),
                    );
                }
                c.extend(b"S\n");
            }
            Mark::Text {
                pos,
                text,
                size,
                color,
            } => {
                let (x, y) = pt(*pos);
                c.extend(format!("{} {} {} rg\n", color[0], color[1], color[2]).as_bytes());
                for (k, line) in text.lines().enumerate() {
                    c.extend(
                        format!(
                            "BT /{FONT_REGULAR} {} Tf {} {} Td ",
                            fmt_num(*size as f64),
                            fmt_num(x),
                            fmt_num(y - k as f64 * *size as f64 * 1.2)
                        )
                        .as_bytes(),
                    );
                    c.extend(pdf_string(line));
                    c.extend(b" Tj ET\n");
                }
            }
            _ => {}
        }
    }
    c.extend(b"Q\n");
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::Effects;

    #[test]
    fn text_and_ink_marks_are_written() {
        let job = crate::calibration::build_test(
            crate::calibration::CalibrationTest::ManualPortrait,
            crate::Paper::A4,
        )
        .unwrap();
        let src = vec![Arc::new(SourceDoc::load_mem(&job.passes[0]).unwrap())];
        let mut c = Composer::new(&src);
        let mut item = PageItem::new(PageRef { doc: 0, page: 0 });
        item.marks.push(Mark::Text {
            pos: [0.1, 0.9],
            text: "Gesehen und freigegeben".into(),
            size: 14.0,
            color: [0.8, 0.0, 0.0],
        });
        item.marks.push(Mark::Ink {
            points: vec![[0.1, 0.5], [0.5, 0.6]],
            width: 2.0,
            color: [0.0, 0.0, 1.0],
        });
        let side = SheetSide {
            width: 595.0,
            height: 842.0,
            placements: vec![Placement::from_item(
                &item,
                Rect::new(0.0, 0.0, 595.0, 842.0),
                true,
            )],
            frames: false,
            punch: None,
        };
        c.add_side(&side, false, &Effects::default()).unwrap();
        let pdf = c.finish().unwrap();
        std::fs::write("/tmp/ds/marktest.pdf", &pdf).unwrap();
        let doc = SourceDoc::load_mem(&pdf).unwrap();
        let content = doc.doc.get_page_content(doc.pages[0].id);
        let s = String::from_utf8_lossy(&content);
        assert!(s.contains("(Gesehen und freigegeben) Tj"), "{s}");
        assert!(s.contains(" RG "), "{s}");
    }
}
