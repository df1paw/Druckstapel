//! Ausgabe an echte Drucker.
//! Linux/Unix: über CUPS (`lp`), das PDF direkt annimmt.
//! Windows: Seiten mit hayro rastern und per GDI an den Druckertreiber schicken.

use druckstapel_core::duplex::FlipEdge;
use druckstapel_core::Paper;

#[derive(Debug, Clone)]
pub struct PrintRequest<'a> {
    pub printer: &'a str,
    pub title: &'a str,
    pub pdf: &'a [u8],
    pub duplex: Option<FlipEdge>,
    pub paper: Paper,
    pub copies: u32,
    /// Drucker im Graustufen-/Schwarzweißmodus ansteuern
    pub grayscale: bool,
}

pub use imp::{default_printer, list_printers, print};

/// Drucker, die als Ziel taugen (ohne unseren eigenen virtuellen Drucker)
pub fn target_printers() -> Vec<String> {
    list_printers()
        .into_iter()
        .filter(|p| !p.eq_ignore_ascii_case(crate::paths::VIRTUAL_PRINTER))
        .collect()
}

#[cfg(unix)]
mod imp {
    use super::PrintRequest;
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub fn list_printers() -> Vec<String> {
        Command::new("lpstat")
            .arg("-e")
            .output()
            .ok()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn default_printer() -> Option<String> {
        let o = Command::new("lpstat").arg("-d").output().ok()?;
        let s = String::from_utf8_lossy(&o.stdout);
        s.split(':')
            .nth(1)
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
    }

    pub fn print(req: &PrintRequest) -> anyhow::Result<()> {
        let sides = req.duplex.map(|e| e.cups_sides()).unwrap_or("one-sided");
        let mut child = Command::new("lp")
            .args(["-d", req.printer, "-t", req.title])
            .args(["-n", &req.copies.max(1).to_string()])
            .args(["-o", &format!("sides={sides}")])
            .args(["-o", &format!("media={}", req.paper.cups_media())])
            .args(["-o", "collate=true", "-o", "fit-to-page=false"])
            .args(if req.grayscale {
                &["-o", "print-color-mode=monochrome", "-o", "ColorModel=Gray"][..]
            } else {
                &[][..]
            })
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                anyhow::anyhow!("„lp“ konnte nicht gestartet werden (CUPS installiert?): {e}")
            })?;
        child.stdin.take().unwrap().write_all(req.pdf)?;
        let out = child.wait_with_output()?;
        if !out.status.success() {
            anyhow::bail!("lp meldet: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(())
    }
}

#[cfg(windows)]
mod imp {
    //! Hinweis: Dieser Teil kann nur auf/für Windows kompiliert werden.
    use super::PrintRequest;
    use crate::render::Rasterizer;
    use druckstapel_core::duplex::FlipEdge;
    use druckstapel_core::Paper;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::Graphics::Printing::*;
    use windows_sys::Win32::Storage::Xps::{EndDoc, EndPage, StartDocW, StartPage, DOCINFOW};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe fn from_wide(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        let mut len = 0;
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }

    pub fn list_printers() -> Vec<String> {
        unsafe {
            let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
            let mut needed = 0u32;
            let mut count = 0u32;
            EnumPrintersW(flags, null(), 4, null_mut(), 0, &mut needed, &mut count);
            if needed == 0 {
                return vec![];
            }
            // u64-Puffer für korrekte Ausrichtung der Strukturen
            let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
            if EnumPrintersW(
                flags,
                null(),
                4,
                buf.as_mut_ptr() as *mut u8,
                needed,
                &mut needed,
                &mut count,
            ) == 0
            {
                return vec![];
            }
            let infos =
                std::slice::from_raw_parts(buf.as_ptr() as *const PRINTER_INFO_4W, count as usize);
            infos.iter().map(|i| from_wide(i.pPrinterName)).collect()
        }
    }

    pub fn default_printer() -> Option<String> {
        unsafe {
            let mut len = 0u32;
            GetDefaultPrinterW(null_mut(), &mut len);
            if len == 0 {
                return None;
            }
            let mut buf = vec![0u16; len as usize];
            if GetDefaultPrinterW(buf.as_mut_ptr(), &mut len) == 0 {
                return None;
            }
            Some(from_wide(buf.as_ptr()))
        }
    }

    fn dmpaper(p: Paper) -> i16 {
        (match p {
            Paper::A4 => DMPAPER_A4,
            Paper::A3 => DMPAPER_A3,
            Paper::A5 => DMPAPER_A5,
            Paper::Letter => DMPAPER_LETTER,
            Paper::Legal => DMPAPER_LEGAL,
        }) as i16
    }

    /// Druckereinstellungen (DEVMODE) holen und anpassen.
    unsafe fn devmode(
        name: &[u16],
        landscape: bool,
        req: &PrintRequest,
    ) -> anyhow::Result<Vec<u64>> {
        let mut h: HANDLE = null_mut();
        if OpenPrinterW(name.as_ptr(), &mut h, null()) == 0 {
            anyhow::bail!("Drucker „{}“ kann nicht geöffnet werden", req.printer);
        }
        let size = DocumentPropertiesW(null_mut(), h, name.as_ptr(), null_mut(), null(), 0);
        if size <= 0 {
            ClosePrinter(h);
            anyhow::bail!("Druckereinstellungen nicht lesbar");
        }
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let dm = buf.as_mut_ptr() as *mut DEVMODEW;
        DocumentPropertiesW(null_mut(), h, name.as_ptr(), dm, null(), DM_OUT_BUFFER);
        let d = &mut *dm;
        d.dmFields |= DM_ORIENTATION | DM_PAPERSIZE | DM_DUPLEX | DM_COPIES | DM_COLLATE;
        if req.grayscale {
            d.dmFields |= DM_COLOR;
            d.dmColor = DMCOLOR_MONOCHROME;
        }
        d.Anonymous1.Anonymous1.dmOrientation = (if landscape {
            DMORIENT_LANDSCAPE
        } else {
            DMORIENT_PORTRAIT
        }) as i16;
        d.Anonymous1.Anonymous1.dmPaperSize = dmpaper(req.paper);
        d.Anonymous1.Anonymous1.dmCopies = req.copies.clamp(1, 999) as i16;
        d.dmCollate = DMCOLLATE_TRUE;
        d.dmDuplex = match req.duplex {
            None => DMDUP_SIMPLEX,
            Some(FlipEdge::Long) => DMDUP_VERTICAL,
            Some(FlipEdge::Short) => DMDUP_HORIZONTAL,
        };
        // Treiber validiert und ergänzt die Änderungen
        DocumentPropertiesW(
            null_mut(),
            h,
            name.as_ptr(),
            dm,
            dm,
            DM_IN_BUFFER | DM_OUT_BUFFER,
        );
        ClosePrinter(h);
        Ok(buf)
    }

    pub fn print(req: &PrintRequest) -> anyhow::Result<()> {
        let raster = Rasterizer::new(req.pdf.to_vec())?;
        if raster.page_count() == 0 {
            return Ok(());
        }
        let (w0, h0) = raster.page_size(0);
        let landscape = w0 > h0;
        let name = wide(req.printer);
        unsafe {
            let dm_buf = devmode(&name, landscape, req)?;
            let dm = dm_buf.as_ptr() as *const DEVMODEW;
            let hdc = CreateDCW(null(), name.as_ptr(), null(), dm);
            if hdc.is_null() {
                anyhow::bail!("Gerätekontext für „{}“ nicht erstellt", req.printer);
            }
            let title = wide(req.title);
            let di = DOCINFOW {
                cbSize: std::mem::size_of::<DOCINFOW>() as i32,
                lpszDocName: title.as_ptr(),
                lpszOutput: null(),
                lpszDatatype: null(),
                fwType: 0,
            };
            if StartDocW(hdc, &di) <= 0 {
                DeleteDC(hdc);
                anyhow::bail!("Druckauftrag konnte nicht gestartet werden");
            }
            let dpi = GetDeviceCaps(hdc, LOGPIXELSX as _).max(72) as f32;
            let phys_w = GetDeviceCaps(hdc, PHYSICALWIDTH as _);
            let phys_h = GetDeviceCaps(hdc, PHYSICALHEIGHT as _);
            let off_x = GetDeviceCaps(hdc, PHYSICALOFFSETX as _);
            let off_y = GetDeviceCaps(hdc, PHYSICALOFFSETY as _);
            let render_dpi = dpi.min(300.0);
            let mut result = Ok(());
            for i in 0..raster.page_count() {
                let img = raster.render_dpi(i, render_dpi);
                // RGBA → BGRA für die DIB
                let mut bgra = img.pixels;
                for px in bgra.chunks_exact_mut(4) {
                    if req.grayscale {
                        let l = ((px[0] as u32 * 77 + px[1] as u32 * 150 + px[2] as u32 * 29) >> 8)
                            as u8;
                        px[0] = l;
                        px[1] = l;
                        px[2] = l;
                    } else {
                        px.swap(0, 2);
                    }
                }
                let mut bmi: BITMAPINFO = std::mem::zeroed();
                bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bmi.bmiHeader.biWidth = img.width as i32;
                bmi.bmiHeader.biHeight = -(img.height as i32); // von oben nach unten
                bmi.bmiHeader.biPlanes = 1;
                bmi.bmiHeader.biBitCount = 32;
                bmi.bmiHeader.biCompression = BI_RGB;
                if StartPage(hdc) <= 0 {
                    result = Err(anyhow::anyhow!("StartPage fehlgeschlagen"));
                    break;
                }
                SetStretchBltMode(hdc, HALFTONE);
                // Seite auf das ganze physische Blatt abbilden (bedruckbarer Bereich beginnt bei off_x/off_y)
                StretchDIBits(
                    hdc,
                    -off_x,
                    -off_y,
                    phys_w,
                    phys_h,
                    0,
                    0,
                    img.width as i32,
                    img.height as i32,
                    bgra.as_ptr() as *const _,
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                EndPage(hdc);
            }
            EndDoc(hdc);
            DeleteDC(hdc);
            result
        }
    }
}

/// Öffnet die Druckereigenschaften des Systems (Papierzufuhr, Qualität, Standardwerte …).
/// Windows: Druckeinstellungen-Dialog des Treibers; sie gelten danach auch für Druckstapel.
/// Linux: Weboberfläche von CUPS (dort „Standardoptionen festlegen“).
pub fn open_properties(printer: &str) -> anyhow::Result<()> {
    use std::process::Command;
    #[cfg(windows)]
    {
        Command::new("rundll32")
            .arg("printui.dll,PrintUIEntry")
            .arg("/e")
            .arg(format!("/n{printer}"))
            .spawn()?;
    }
    #[cfg(not(windows))]
    {
        let enc: String = printer
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        Command::new("xdg-open")
            .arg(format!("http://localhost:631/printers/{enc}"))
            .spawn()?;
    }
    Ok(())
}
