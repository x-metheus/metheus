use std::io::{Cursor, Read, Write};

use anyhow::Result;
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

use super::{ParseStatus, markdown::parse_pptx, private_library, upload_and_parse};

const DECK: &[u8] = include_bytes!("../markdown/fixtures/dispatch.pptx");
const PRESENTATION: &str = "ppt/presentation.xml";
const SLIDES: &str = "ppt/_rels/presentation.xml.rels";
const NOTES: &str = "ppt/slides/_rels/slide2.xml.rels";

fn altered(part: &str, from: &str, to: &str) -> Result<Vec<u8>> {
    let mut deck = ZipArchive::new(Cursor::new(DECK))?;
    let mut out = ZipWriter::new(Cursor::new(Vec::new()));
    let mut changed = false;
    for i in 0..deck.len() {
        let mut entry = deck.by_index(i)?;
        if entry.name()? == part {
            let mut xml = String::new();
            entry.read_to_string(&mut xml)?;
            assert!(xml.contains(from));
            out.start_file(part, SimpleFileOptions::default())?;
            out.write_all(xml.replacen(from, to, 1).as_bytes())?;
            changed = true;
        } else {
            out.raw_copy_file(entry)?;
        }
    }
    assert!(changed);
    Ok(out.finish()?.into_inner())
}

#[test]
fn pptx_rejects_missing_duplicate_or_external_slide_and_notes_references() -> Result<()> {
    for (part, from, to) in [
        (PRESENTATION, "r:id=\"rId1\"", "r:id=\"unknown\""),
        (PRESENTATION, "<p:sldIdLst>", "<p:sldIdLst/><p:sldIdLst>"),
        (PRESENTATION, "r:id=\"rId1\"", "r:id=\"rId2\""),
        (PRESENTATION, "id=\"256\"", "id=\"257\""),
        (SLIDES, "Id=\"rId1\"", "Id=\"rId2\""),
        (SLIDES, "slides/slide1.xml", "slides/slide2.xml"),
        (SLIDES, "slides/slide1.xml", "slides/missing.xml"),
        (SLIDES, "slides/slide1.xml", "slides/../slides/slide1.xml"),
        (
            SLIDES,
            "slides/slide1.xml",
            "https://example.invalid/slide.xml",
        ),
        (SLIDES, "Target=", "TargetMode=\"External\" Target="),
        (NOTES, "Target=", "TargetMode=\"External\" Target="),
        (NOTES, "../notesSlides/", "file:///notesSlides/"),
        (NOTES, "notesSlide7.xml", "missing.xml"),
        (NOTES, "notesSlide7.xml", "%2e%2e/notesSlide7.xml"),
        (NOTES, "Id=\"rId2\"", "Id=\"rId1\""),
        (
            NOTES,
            "</Relationships>",
            r#"<Relationship Id="more" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide7.xml"/></Relationships>"#,
        ),
        ("ppt/notesSlides/notesSlide7.xml", "</p:notes>", ""),
        ("ppt/slides/slide1.xml", "<p:sld ", "<!DOCTYPE sld><p:sld "),
        ("ppt/slides/slide1.xml", "<p:cSld>", "<p:cSld><p:spTree/>"),
    ] {
        assert!(
            parse_pptx(&altered(part, from, to)?).is_err(),
            "accepted {part} replacing {from} with {to}"
        );
    }
    Ok(())
}

#[test]
fn pptx_unused_list_styles_do_not_turn_titles_into_list_items() -> Result<()> {
    let bytes = altered(
        "ppt/slides/slide1.xml",
        "<a:lstStyle/>",
        r#"<a:lstStyle><a:lvl9pPr><a:buChar char="•"/></a:lvl9pPr></a:lstStyle>"#,
    )?;
    assert!(parse_pptx(&bytes)?[1].markdown.starts_with("**签收手续**"));
    Ok(())
}

#[test]
fn pptx_applies_shared_limits_to_slide_notes_and_archive_expansion() -> Result<()> {
    let oversized = altered(
        "ppt/notesSlides/notesSlide7.xml",
        "barometer",
        &"x".repeat(1024 * 1024 + 1),
    )?;
    assert!(parse_pptx(&oversized).is_err());

    // A small declared size in both headers cannot hide the actual expansion.
    let mut forged = DECK.to_vec();
    for (signature, offset) in [(b"PK\x03\x04", 22), (b"PK\x01\x02", 24)] {
        let field = forged.windows(4).rposition(|s| s == signature).unwrap() + offset;
        forged[field..field + 4].copy_from_slice(&32_u32.to_le_bytes());
    }
    assert!(parse_pptx(&forged).is_err());
    Ok(())
}

#[tokio::test]
async fn pptx_malformed_last_slide_publishes_no_partial_evidence() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let bytes = altered("ppt/slides/slide1.xml", "</p:sld>", "")?;
    let doc = upload_and_parse(&owner, "dispatch.pptx", bytes.clone()).await?;
    assert_eq!(doc.parse_status, ParseStatus::Failed);
    assert!(owner.search_chunks("Northbound", 1).await?.is_empty());
    let metadata = owner.search_hits("dispatch", 1).await?;
    assert!(metadata.hits[0].chunk.is_none());
    assert_eq!(
        owner.asset(doc.asset_id.unwrap()).await?.unwrap().content,
        Some(bytes)
    );
    Ok(())
}

#[tokio::test]
async fn pptx_long_notes_keep_slide_identity_beyond_the_title_chunk() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let bytes = altered(
        "ppt/notesSlides/notesSlide7.xml",
        "barometer.",
        &format!("{} Final reading: altimeter.", "航程".repeat(500)),
    )?;
    let doc = upload_and_parse(&owner, "dispatch.pptx", bytes).await?;
    let title = owner.search_hits("Northbound", 1).await?;
    let first = title.hits[0].chunk.as_ref().unwrap();
    let more = owner.search_chunks("altimeter", 1).await?;
    assert_eq!(more[0].document_id, doc.id);
    assert!(more[0].chunk_index > first.chunk_index);
    assert_eq!(more[0].page_number, Some(1));
    assert_eq!(more[0].section_path.as_deref(), Some("Slide 1"));
    assert!(more[0].text.contains("Final reading"));
    Ok(())
}

#[tokio::test]
async fn pptx_upload_returns_slide_evidence_for_titles_body_tables_and_notes() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let doc = upload_and_parse(&owner, "dispatch.pptx", DECK.to_vec()).await?;
    assert_eq!(doc.parse_status, ParseStatus::Ready);
    for (query, slide, context) in [
        ("Northbound", 1, "冷链运输"),
        ("冷链运输", 1, "Inspect seals"),
        ("Dover", 1, "香料"),
        ("barometer", 1, "提醒船长"),
        ("签收手续", 3, "countersignature"),
    ] {
        let page = owner.search_hits(query, 1).await?;
        let evidence = page.hits[0].chunk.as_ref().unwrap();
        assert_eq!(evidence.document_id, doc.id);
        assert_eq!(evidence.page_number, Some(slide));
        assert_eq!(evidence.section_path, Some(format!("Slide {slide}")));
        let chunks = owner.search_chunks(query, 1).await?;
        assert_eq!(chunks[0].chunk_index, evidence.chunk_index);
        assert!(chunks[0].text.contains(context));
    }
    assert!(owner.search_chunks("AutoNumber", 1).await?.is_empty());
    Ok(())
}
