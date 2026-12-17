use super::*;
use serde_json::json;

const WORKBOOKS: [(&str, &[u8]); 3] = [
    (
        "ledger.xlsx",
        include_bytes!("../markdown/fixtures/ledger.xlsx"),
    ),
    (
        "ledger.xls",
        include_bytes!("../markdown/fixtures/ledger.xls"),
    ),
    (
        "ledger.ods",
        include_bytes!("../markdown/fixtures/ledger.ods"),
    ),
];

#[tokio::test]
async fn spreadsheet_later_reads_keep_exact_headers_blank_cells_and_physical_rows() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let evidence = LibraryEvidence::default();
    for (name, bytes) in WORKBOOKS {
        let doc = upload_and_parse(&owner, name, bytes.to_vec()).await?;
        for (start, range, rows, more) in [
            (4, "A4:D4", json!([["東京", "Parcel", "7", "先払い"]]), true),
            (
                5,
                "A5:D6",
                json!([
                    ["Porto", null, "45.5", "été & 海"],
                    ["Rotterdam", "NL-9", "99.25", "quarantine"]
                ]),
                false,
            ),
        ] {
            let page = owner
                .read_sheet_evidence(
                    doc.id,
                    Some(doc.document_revision),
                    "发运 Ledger".into(),
                    start,
                    Some(rows.as_array().unwrap().len() as u32),
                    &evidence,
                )
                .await?
                .unwrap();
            assert_eq!(
                page["headers"],
                json!(["港口", "Line | ID", "Cost (€)", "Note"])
            );
            assert_eq!(page["header_row"], 1);
            assert_eq!(page["rows"], rows, "{name}");
            assert_eq!(page["more"], more);
            assert_eq!(page["cell_range"], range);
            assert!(page["citation"].as_str().unwrap().starts_with("[[cite:"));
        }
        let other = owner
            .read_sheet_evidence(doc.id, None, "Tarifs".into(), 1, None, &evidence)
            .await?
            .unwrap();
        assert_eq!(
            other["rows"],
            json!([["Ville", "Taux"], ["Montréal", "1.25"]])
        );
        assert_eq!(other["cell_range"], "A1:B2");
    }
    Ok(())
}

#[tokio::test]
async fn spreadsheet_reads_refuse_foreign_removed_stale_mixed_and_excessive_targets() -> Result<()>
{
    let (_dir, _home, owner) = private_library().await?;
    let other = owner
        .store
        .knowledge_index(owner.store.create_bot("Other".into()).await?.id);
    let doc = upload_and_parse(&owner, "ledger.xls", WORKBOOKS[1].1.to_vec()).await?;
    let text = upload_and_parse(&owner, "ledger.txt", b"Private body".to_vec()).await?;
    let evidence = LibraryEvidence::default();
    let sheet = "发运 Ledger";
    for (index, id, name, start, limit) in [
        (&other, doc.id, sheet, 1, 1),
        (&owner, text.id, sheet, 1, 1),
        (&owner, doc.id, "missing", 1, 1),
        (&owner, doc.id, sheet, 0, 1),
        (&owner, doc.id, sheet, 7, 1),
        (&owner, doc.id, sheet, 6, 2),
        (&owner, doc.id, sheet, 1, 0),
        (&owner, doc.id, sheet, 1, 101),
        (&owner, doc.id, sheet, u32::MAX, 2),
    ] {
        assert!(
            index
                .read_sheet_evidence(id, None, name.into(), start, Some(limit), &evidence)
                .await?
                .is_none()
        );
    }
    owner
        .reindex(doc.id, doc.parser_version.unwrap(), None)
        .await?;
    assert!(
        owner
            .read_sheet_evidence(
                doc.id,
                Some(doc.document_revision),
                sheet.into(),
                1,
                Some(1),
                &evidence
            )
            .await?
            .is_none()
    );
    owner.remove(doc.id).await?;
    assert!(
        owner
            .read_sheet_evidence(doc.id, None, sheet.into(), 1, Some(1), &evidence)
            .await?
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn spreadsheet_reads_use_cached_values_and_exclude_annotations_and_formulas() -> Result<()> {
    let (_dir, _home, owner) = private_library().await?;
    let evidence = LibraryEvidence::default();
    let xlsx = replace_xml(
        WORKBOOKS[0].1,
        "xl/worksheets/sheet1.xml",
        "<v>18.75</v>",
        "<f>100+200</f><v>18.75</v>",
    )?;
    let ods = replace_xml(
        WORKBOOKS[2].1,
        "content.xml",
        "<text:p>深圳</text:p>",
        "<office:annotation><text:p>internal note</text:p></office:annotation><text:p>深圳</text:p>",
    )?;
    for (name, bytes) in [("formula.xlsx", xlsx), ("note.ods", ods)] {
        let doc = upload_and_parse(&owner, name, bytes).await?;
        let data = owner
            .read_sheet_evidence(doc.id, None, "发运 Ledger".into(), 2, Some(1), &evidence)
            .await?
            .unwrap();
        assert_eq!(data["rows"], json!([["深圳", "CX-001", "18.75", "经香港"]]));
    }
    let wide = replace_xml(
        WORKBOOKS[2].1,
        "content.xml",
        "<text:p>深圳</text:p>",
        &format!("<text:p>{}</text:p>", "汉".repeat(12_000)),
    )?;
    let doc = upload_and_parse(&owner, "wide.ods", wide).await?;
    assert_eq!(doc.parse_status, ParseStatus::Ready);
    assert!(
        owner
            .read_sheet_evidence(doc.id, None, "发运 Ledger".into(), 2, Some(1), &evidence)
            .await?
            .is_none()
    );
    Ok(())
}

#[test]
fn spreadsheet_rejects_oversized_or_ambiguous_coordinates_before_indexing() -> Result<()> {
    use markdown::spreadsheet::parse;
    let worksheet = "xl/worksheets/sheet1.xml";
    for (part, from, to) in [
        (worksheet, "A1:D6", "A1:XFD1048576"),
        (worksheet, "r=\"D6\"", "r=\"IV99999\""),
        (worksheet, "r=\"D6\"", "r=\"A1\""),
        ("xl/workbook.xml", "r:id=\"rId4\"", "r:id=\"rId3\""),
        (
            "xl/_rels/workbook.xml.rels",
            "worksheets/sheet2.xml",
            "worksheets/sheet1.xml",
        ),
    ] {
        let bytes = replace_xml(WORKBOOKS[0].1, part, from, to)?;
        assert!(parse(Some(assets::XLSX), &bytes).is_err(), "{part} {to}");
    }
    for (tag, attr) in [
        ("table-row", "number-rows-repeated"),
        ("table-cell", "number-columns-repeated"),
    ] {
        let bytes = replace_xml(
            WORKBOOKS[2].1,
            "content.xml",
            &format!("<table:{tag} "),
            &format!("<table:{tag} table:{attr}=\"4294967295\" "),
        )?;
        assert!(parse(Some(assets::ODS), &bytes).is_err());
    }
    // Two BIFF8 BoundSheet records must not expand the same worksheet stream twice.
    let mut repeated = WORKBOOKS[1].1.to_vec();
    let pointer = |tag: [u8; 4]| repeated.windows(4).position(|w| w == tag).unwrap() + 4;
    let first = pointer([0x85, 0, 26, 0]);
    let second = pointer([0x85, 0, 14, 0]);
    repeated.copy_within(first..first + 4, second);
    assert!(parse(Some(assets::XLS), &repeated).is_err());
    // Move the last BIFF8 LabelSst from D6 to IV65536, leaving DIMENSIONS unchanged.
    let mut sparse = WORKBOOKS[1].1.to_vec();
    let index = sparse
        .windows(8)
        .position(|w| w == [0xfd, 0, 10, 0, 5, 0, 3, 0])
        .unwrap();
    sparse[index + 4..index + 8].copy_from_slice(&[0xff, 0xff, 0xff, 0]);
    assert!(parse(Some(assets::XLS), &sparse).is_err());
    let mut forged = WORKBOOKS[0].1.to_vec();
    for (signature, offset) in [(b"PK\x03\x04", 22), (b"PK\x01\x02", 24)] {
        let field = forged.windows(4).rposition(|s| s == signature).unwrap() + offset;
        forged[field..field + 4].copy_from_slice(&32_u32.to_le_bytes());
    }
    assert!(parse(Some(assets::XLSX), &forged).is_err());
    Ok(())
}

#[tokio::test]
async fn spreadsheet_upload_indexes_sheet_summaries_without_later_entries() -> Result<()> {
    for (name, bytes) in WORKBOOKS {
        let (_dir, _home, owner) = private_library().await?;
        let doc = upload_and_parse(&owner, name, bytes.to_vec()).await?;
        assert_eq!(doc.parse_status, ParseStatus::Ready, "{name}");
        let page = owner
            .read_chunks(doc.id, None, ReadTarget::Start)
            .await?
            .unwrap();
        assert_eq!(page.chunks.len(), 2);
        for (query, sheet) in [
            ("Ledger", "发运 Ledger"),
            ("Cost", "发运 Ledger"),
            ("Montréal", "Tarifs"),
        ] {
            let hits = owner.search_hits(query, 1).await?;
            assert_eq!(
                hits.hits[0].chunk.as_ref().unwrap().sheet.as_deref(),
                Some(sheet)
            );
        }
        assert!(owner.search_hits("quarantine", 1).await?.hits.is_empty());
    }
    Ok(())
}
