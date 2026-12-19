use std::io::{Cursor, Write};

use anyhow::Result;
use futures::stream;
use metheus_protocol::library::UploadTarget;
use tokio::time::timeout;
use zip::write::SimpleFileOptions;

use super::{
    BotLibrary, DEADLINE, KnowledgeIndex, ParseStatus, Uuid,
    markdown::{ChunkBudget, parse_docx},
    private_library, stage,
};

const FILING: &[u8] = include_bytes!("../markdown/fixtures/filing.docx");

fn package(document: &str, extra: &[(&str, &str)]) -> Result<Vec<u8>> {
    let types = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
        <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
    </Types>"#;
    archive(
        &[
            ("[Content_Types].xml", types),
            ("word/document.xml", document),
        ],
        extra,
    )
}

fn archive(primary: &[(&str, &str)], extra: &[(&str, &str)]) -> Result<Vec<u8>> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, content) in primary.iter().chain(extra) {
        writer.start_file(
            name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
        )?;
        writer.write_all(content.as_bytes())?;
    }
    Ok(writer.finish()?.into_inner())
}

#[test]
fn docx_rejects_ambiguous_package_names_and_mismatched_headers() -> Result<()> {
    use super::assets::checked_archive;
    for name in [
        "word/../leak",
        "C:/word/document.xml",
        "word\\other.xml",
        "word/./document.xml",
        "word//document.xml",
    ] {
        assert!(
            checked_archive(&package("<doc/>", &[(name, "text")])?).is_err(),
            "accepted {name}"
        );
    }
    let mut conflicting = package("<doc/>", &[])?;
    // Change the local header alone while leaving the central directory intact.
    conflicting[30] = b'X';
    assert!(checked_archive(&conflicting).is_err());

    // Both headers lie about the expansion of a part the parser would skip.
    let mut bomb = package("<doc/>", &[("word/media/extra", &"X".repeat(1024 * 1024))])?;
    for (signature, offset) in [(b"PK\x03\x04", 22), (b"PK\x01\x02", 24)] {
        let position = bomb.windows(4).rposition(|s| s == signature).unwrap() + offset;
        bomb[position..position + 4].copy_from_slice(&32_u32.to_le_bytes());
    }
    assert!(checked_archive(&bomb).is_err());
    Ok(())
}

#[test]
fn docx_corrupt_or_excessive_xml_is_rejected_without_partial_body() -> Result<()> {
    let start = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>first</w:t></w:r></w:p>"#;
    let end = "</w:body></w:document>";
    let invalid_manifest = archive(
        &[
            ("[Content_Types].xml", "<Types"),
            ("word/document.xml", &format!("{start}{end}")),
        ],
        &[],
    )?;
    assert!(parse_docx(&invalid_manifest).is_err());
    for document in [
        start.to_owned(),
        format!("{start}{end}<second/>"),
        format!("<!DOCTYPE document [<!ENTITY x 'untrusted'>]>{start}{end}"),
        format!(
            "{start}{}{end}",
            "<w:sdt>".repeat(129) + &"</w:sdt>".repeat(129)
        ),
        format!(
            "{start}<w:p><w:r><w:t>{}</w:t></w:r></w:p>{end}",
            "x".repeat(1024 * 1024 + 64)
        ),
        format!("{start}{end}")
            .replace("<w:body>", "<w:body/>")
            .replace("</w:body>", ""),
    ] {
        assert!(
            parse_docx(&package(&document, &[])?).is_err(),
            "accepted malformed Word XML of length {}",
            document.len()
        );
    }
    Ok(())
}

#[test]
fn docx_table_keeps_word_empty_rows_and_escapes_multiline_cells() -> Result<()> {
    let bytes = super::replace_xml(
        FILING,
        "word/document.xml",
        "Carrier</w:t></w:r></w:p></w:tc></w:tr>",
        r"A\B|C</w:t><w:br/><w:t>D</w:t></w:r></w:p><w:p><w:r><w:t>E</w:t></w:r></w:p></w:tc></w:tr><w:tr/>",
    )?;
    let sections = parse_docx(&bytes)?;
    assert!(sections.iter().any(|s| s.markdown.contains(
        "| 仓库 | A\\\\B\\|C<br>D<br>E |\n| --- | --- |\n\n| 海淀库区 | Kingston \\| South |"
    )));
    Ok(())
}

#[tokio::test]
async fn office_continuations_keep_bounded_fields_beyond_the_heading_width() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let cell = |value: &str| format!("<w:tc><w:p><w:r><w:t>{value}</w:t></w:r></w:p></w:tc>");
    let document = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:tbl><w:tr>{}</w:tr><w:tr>{}</w:tr><w:tr>{}{}{}{}{}</w:tr></w:tbl></w:body></w:document>"#,
        cell("field").repeat(30),
        cell("entry").repeat(30),
        cell("East"),
        cell("West|Lake"),
        cell(""),
        cell(r"A\B"),
        cell("Town").repeat(29),
    );
    let (id, status) = upload_and_wait(&owner, &package(&document, &[])?).await?;
    assert_eq!(status, ParseStatus::Ready);
    let page = owner
        .read_chunks(id, None, super::ReadTarget::Start)
        .await?
        .unwrap();
    let last = page
        .chunks
        .into_iter()
        .last()
        .unwrap()
        .into_passage(&page.document);
    assert!(!last.text.contains("---"));
    let [records, _] = super::markdown::tables(std::iter::once(&last));
    let row = records[0].rows.last().unwrap();
    assert_eq!(row.len(), 33);
    assert_eq!(&row[..4], ["East", "West|Lake", "", r"A\B"]);
    Ok(())
}

#[test]
fn docx_deep_headings_and_literal_markdown_keep_word_breadcrumbs() -> Result<()> {
    let document = r##"<d:document xmlns:d="http://purl.oclc.org/ooxml/wordprocessingml/main"><d:body>
        <d:p><d:pPr><d:pStyle d:val="Heading6"/></d:pPr><d:r><d:t>Agreement</d:t></d:r></d:p>
        <d:p><d:pPr><d:pStyle d:val="Heading7"/></d:pPr><d:r><d:t>Section &#x4E00;</d:t></d:r></d:p>
        <d:p><d:r><d:t># Literal reference</d:t></d:r></d:p>
        <d:p><d:pPr><d:numPr><d:numId d:val="1"/></d:numPr></d:pPr><d:r><d:t>Terms</d:t></d:r></d:p>
        <d:p><d:pPr><d:pStyle d:val="ListNumber"/></d:pPr><d:r><d:t>Sign</d:t></d:r></d:p>
        </d:body></d:document>"##;
    let chunks = ChunkBudget::default().split(parse_docx(&package(document, &[])?)?)?;
    assert_eq!(chunks.len(), 2);
    assert_eq!(
        chunks[1].section_path.as_deref(),
        Some("Agreement > Section 一")
    );
    assert!(chunks[1].markdown.contains("- Terms"));
    assert!(chunks[1].markdown.contains("1. Sign"));
    Ok(())
}

async fn upload_and_wait(owner: &BotLibrary, bytes: &[u8]) -> Result<(Uuid, ParseStatus)> {
    let mut upload = stage("filing.docx");
    upload.target = UploadTarget::Library;
    let receipt = owner
        .upload(upload, stream::iter(bytes.chunks(47).map(Ok::<_, ()>)))
        .await?;
    let id = receipt.document_id.unwrap();
    Ok((id, wait_for_parse(owner, id).await?))
}

async fn wait_for_parse(owner: &BotLibrary, id: Uuid) -> Result<ParseStatus> {
    timeout(DEADLINE, async {
        loop {
            let document = owner.document(id).await?.unwrap().1;
            match document.parse_status {
                ParseStatus::Pending | ParseStatus::Running => tokio::task::yield_now().await,
                status => return Ok(status),
            }
        }
    })
    .await?
}

#[tokio::test]
async fn private_dispatch_leaves_unrecognized_parser_versions_pending() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let (unknown, _) = upload_and_wait(&owner, FILING).await?;
    let (supported, _) = upload_and_wait(&owner, FILING).await?;
    owner.reindex(unknown, "docx-v2".into(), None).await?;
    owner.reindex(supported, "docx-v1".into(), None).await?;
    owner.dispatch_private([unknown, supported]);
    assert_eq!(wait_for_parse(&owner, supported).await?, ParseStatus::Ready);
    let doc = owner.document(unknown).await?.unwrap().1;
    assert_eq!(doc.parse_status, ParseStatus::Pending);
    Ok(())
}

#[tokio::test]
async fn docx_bad_xml_leaves_only_metadata_and_the_original() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let bytes = package(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>unpublished</w:t></w:r></w:p>"#,
        &[],
    )?;
    let (id, status) = upload_and_wait(&owner, &bytes).await?;
    assert_eq!(status, ParseStatus::Failed);
    assert!(owner.search_hits("unpublished", 1).await?.hits.is_empty());
    let page = owner.search_hits("filing", 1).await?;
    let hit = &page.hits[0];
    assert_eq!(hit.document.id, id);
    assert!(hit.chunk.is_none());
    let asset = owner.asset(hit.document.asset_id.unwrap()).await?.unwrap();
    assert_eq!(asset.content, bytes);
    Ok(())
}

#[tokio::test]
async fn docx_upload_indexes_bilingual_clauses_under_their_headings() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let (id, status) = upload_and_wait(&owner, FILING).await?;
    assert_eq!(status, ParseStatus::Ready);
    for query in ["付款期限", "Settlement"] {
        let page = owner.search_hits(query, 1).await?;
        let evidence = page.hits[0].chunk.as_ref().unwrap();
        assert_eq!(evidence.document_id, id);
        assert_eq!(
            evidence.section_path.as_deref(),
            Some("采购合同 > Settlement")
        );
        assert!(evidence.text.contains("付款期限为 30 days & fees"));
    }
    for query in ["境内交割", "海淀库区", "Kingston", "回执"] {
        let page = owner.search_hits(query, 1).await?;
        let evidence = page.hits[0].chunk.as_ref().unwrap();
        assert_eq!(
            evidence.section_path.as_deref(),
            Some("采购合同 > Settlement > 境内交割")
        );
        assert!(evidence.text.contains("Kingston"));
        assert!(!evidence.text.contains("Replacement"));
    }
    Ok(())
}
