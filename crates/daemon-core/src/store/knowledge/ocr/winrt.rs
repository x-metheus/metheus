//! Windows.Media.Ocr uses one installed recognizer per language.

use std::collections::HashSet;

use anyhow::{Context, Result, ensure};
use image::GrayImage;
#[cfg(windows)]
use windows::{
    Globalization::Language,
    Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::Foundation::REGDB_E_CLASSNOTREG,
};

use super::super::assets::IMAGE_DIMENSION;
use crate::{attachments::decode_static_image, lexical::is_cjk};

#[cfg(windows)]
pub(in crate::store::knowledge) fn installed_languages() -> Result<Vec<String>> {
    // windows-core initializes the MTA on demand and caches agile factories for
    // the process. Tearing down the last apartment after a probe can invalidate
    // the cached OcrEngine factory before the next probe or blocking worker.
    let installed = match OcrEngine::AvailableRecognizerLanguages() {
        Err(e) if e.code() == REGDB_E_CLASSNOTREG => return Ok(Vec::new()),
        other => other?,
    };
    (0..installed.Size()?)
        .map(|i| Ok(installed.GetAt(i)?.LanguageTag()?.to_string()))
        .collect()
}

#[cfg(windows)]
pub(super) fn detect() -> Option<super::HostOcr> {
    let tags = languages(installed_languages().ok()?);
    if tags.is_empty() {
        return None;
    }
    Some(std::sync::Arc::new(move |bytes| recognize(bytes, &tags)))
}

#[cfg(windows)]
fn recognize(bytes: &[u8], tags: &[String]) -> Result<String> {
    let pixels = gray8(bytes, OcrEngine::MaxImageDimension()?)?;
    let writer = DataWriter::new()?;
    writer.WriteBytes(pixels.as_raw())?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &writer.DetachBuffer()?,
        BitmapPixelFormat::Gray8,
        pixels.width().try_into()?,
        pixels.height().try_into()?,
    )?;
    let mut readings = Vec::new();
    for tag in tags {
        let language = Language::CreateLanguage(&tag.as_str().into())?;
        // A pack may have been removed since startup. Try the remaining profiles.
        let Ok(engine) = OcrEngine::TryCreateFromLanguage(&language) else {
            continue;
        };
        let lines = engine.RecognizeAsync(&bitmap)?.join()?.Lines()?;
        let mut reading = Vec::new();
        for i in 0..lines.Size()? {
            reading.push(lines.GetAt(i)?.Text()?.to_string());
        }
        readings.push(reading);
    }
    ensure!(!readings.is_empty(), "no Windows OCR recognizers available");
    Ok(page_text(readings))
}

fn page_text(readings: Vec<Vec<String>>) -> String {
    let mut seen = HashSet::new();
    let mut page = String::new();
    for lines in readings {
        for line in &lines {
            // Keep repeated rows within a reading, skip repeats from other languages.
            if seen.contains(line) {
                continue;
            }
            if !page.is_empty() {
                page.push('\n');
            }
            // WinRT can separate individual ideographs, breaking CJK bigram search.
            let mut previous_cjk = false;
            for (i, word) in line.split_whitespace().enumerate() {
                if i > 0 && !(previous_cjk && word.starts_with(is_cjk)) {
                    page.push(' ');
                }
                page.push_str(word);
                previous_cjk = word.ends_with(is_cjk);
            }
        }
        seen.extend(lines);
    }
    page
}

fn gray8(bytes: &[u8], limit: u32) -> Result<GrayImage> {
    ensure!(limit > 0, "invalid Windows OCR dimension");
    let image = decode_static_image(image::guess_format(bytes)?, bytes, IMAGE_DIMENSION)
        .context("invalid OCR image")?;
    // Composite transparent pixels over white paper before shrinking the image.
    let pixels = if image.color().has_alpha() {
        let pixels = image.into_luma_alpha8();
        GrayImage::from_fn(pixels.width(), pixels.height(), |x, y| {
            let [gray, alpha] = pixels.get_pixel(x, y).0.map(u16::from);
            image::Luma([(255 - (255 - gray) * alpha / 255) as u8])
        })
    } else {
        image.into_luma8()
    };
    if pixels.width().max(pixels.height()) > limit {
        Ok(image::DynamicImage::ImageLuma8(pixels)
            .thumbnail(limit, limit)
            .into_luma8())
    } else {
        Ok(pixels)
    }
}

// English locales share a script. Keep both Chinese scripts when installed.
fn languages(installed: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<String> {
    let mut english = false;
    let mut selected = Vec::new();
    for tag in installed {
        let tag = tag.as_ref();
        let primary = tag.split('-').next().unwrap_or_default();
        if primary.eq_ignore_ascii_case("zh") {
            selected.push(tag.to_owned());
        } else if !english && primary.eq_ignore_ascii_case("en") {
            selected.push(tag.to_owned());
            english = true;
        }
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_ocr_reprobes_languages_after_worker_exit() -> Result<()> {
        // Overlapping workers could keep the MTA alive and mask premature teardown.
        fn probe() -> Result<Vec<String>> {
            let mut tags = std::thread::spawn(installed_languages)
                .join()
                .expect("OCR probe panicked")?;
            tags.sort_unstable();
            Ok(tags)
        }

        eprintln!("Windows OCR: probing on first worker");
        let installed = probe()?;
        for worker in 2..=3 {
            eprintln!("Windows OCR: probing on worker {worker} after previous worker exited");
            assert_eq!(probe()?, installed);
        }
        Ok(())
    }

    #[test]
    fn windows_ocr_preserves_searchable_words_across_recognizers() {
        let english = vec!["Payment receipt".to_owned(), "Total CNY 12.00".to_owned()];
        let chinese = vec![
            "收 款 凭 证 银行 ABC".to_owned(),
            "Total CNY 12.00".to_owned(),
        ];
        assert_eq!(
            page_text(vec![english, chinese]),
            "Payment receipt\nTotal CNY 12.00\n收款凭证银行 ABC"
        );
    }

    #[test]
    fn windows_ocr_fits_opaque_gray_pixels_to_the_host_limit() -> anyhow::Result<()> {
        let mut image = image::RgbaImage::new(6, 2);
        image.put_pixel(0, 0, image::Rgba([0, 0, 0, 255]));
        let mut png = std::io::Cursor::new(Vec::new());
        image.write_to(&mut png, image::ImageFormat::Png)?;
        let bytes = png.get_ref();
        let pixels = gray8(bytes, 20)?;
        assert_eq!(pixels.dimensions(), (6, 2));
        assert_eq!(&pixels.as_raw()[..2], &[0, 255]);
        assert_eq!(gray8(bytes, 3)?.dimensions(), (3, 1));
        assert!(gray8(bytes, 0).is_err());
        assert!(gray8(b"broken", 20).is_err());
        Ok(())
    }

    #[test]
    fn windows_ocr_uses_only_installed_english_and_chinese_profiles() {
        assert!(languages(["fr-FR", "eng", "zho"]).is_empty());
        assert_eq!(languages(["en-GB", "en-US"]), ["en-GB"]);
        assert_eq!(languages(["zh-Hant-TW"]), ["zh-Hant-TW"]);
        assert_eq!(
            languages(["zh-CN", "fr", "EN-us", "zh-TW"]),
            ["zh-CN", "EN-us", "zh-TW"]
        );
    }
}
