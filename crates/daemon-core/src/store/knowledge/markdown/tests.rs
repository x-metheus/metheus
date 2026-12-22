use super::*;

#[test]
fn docx_retains_word_structure_and_resolves_localized_styles() -> Result<()> {
    let sections = parse_docx(include_bytes!("fixtures/filing.docx"))?;
    let chunks = ChunkBudget::default().split(sections)?;
    let paths: Vec<_> = chunks
        .iter()
        .map(|chunk| chunk.section_path.as_deref().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "采购合同",
            "采购合同 > Settlement",
            "采购合同 > Settlement > 境内交割",
            "采购合同 > Warranty"
        ]
    );
    assert!(chunks[1].markdown.contains("1. 核对发票\n2. Remit balance"));
    let delivery = &chunks[2].markdown;
    assert!(
        delivery.contains("| 仓库 | Carrier |\n| --- | --- |\n| 海淀库区 | Kingston \\| South |")
    );
    assert!(delivery.contains("签收[^7]"));
    assert!(delivery.contains("[^7]: 验收以回执为准。"));
    assert!(!delivery.contains("ignored separator"));
    Ok(())
}

#[test]
fn pptx_follows_presentation_order_and_keeps_notes_with_their_slide() -> Result<()> {
    // The deck presents slide2.xml (with notesSlide7.xml), blank slide3.xml, then slide1.xml.
    let sections = parse_pptx(include_bytes!("fixtures/dispatch.pptx"))?;
    let chunks = ChunkBudget::default().split(sections)?;
    assert_eq!(chunks.len(), 2);
    for (chunk, number) in chunks.iter().zip([1, 3]) {
        assert_eq!(chunk.locator, Locator::Slide(number));
        assert_eq!(chunk.section_path, Some(format!("Slide {number}")));
        assert_eq!(chunk.extraction_method, ExtractionMethod::Parser);
    }
    let first = &chunks[0].markdown;
    assert!(first.starts_with("**Northbound 航线**\n\n冷链运输 & freight"));
    assert!(first.contains("- Inspect seals\n    1. 拍照留存"));
    assert!(first.contains("| Port | 货物 |\n| --- | --- |\n| Dover \\| East | 香料 |"));
    assert!(first.ends_with("**Speaker notes**\n\n提醒船长：check the barometer."));
    assert_eq!(
        chunks[1].markdown,
        "**签收手续**\n\nObtain a countersignature\n\n\\# Literal"
    );
    Ok(())
}

#[test]
fn spreadsheet_summaries_keep_sheet_coordinates_and_a_bounded_sample() -> Result<()> {
    use super::super::assets::{ODS, XLS, XLSX};
    for (mime, bytes) in [
        (XLSX, include_bytes!("fixtures/ledger.xlsx").as_slice()),
        (XLS, include_bytes!("fixtures/ledger.xls").as_slice()),
        (ODS, include_bytes!("fixtures/ledger.ods").as_slice()),
    ] {
        let sheets = spreadsheet::parse(Some(mime), bytes)?;
        let chunks =
            ChunkBudget::default().split(sheets.iter().map(spreadsheet::Sheet::summary))?;
        assert_eq!(chunks.len(), 2);
        assert_eq!(
            chunks[0].locator,
            Locator::Sheet {
                name: "发运 Ledger".into(),
                row_start: 1,
                row_end: 6
            }
        );
        for expected in ["发运 Ledger", "6 rows", "港口", "Cost (€)", "深圳", "18.75"] {
            assert!(chunks[0].markdown.contains(expected), "{mime}: {expected}");
        }
        assert!(!chunks[0].markdown.contains("Rotterdam"));
        assert!(chunks[1].markdown.contains("Montréal"));
    }
    Ok(())
}

#[test]
fn adjacent_prose_windows_share_short_paragraphs_but_never_cross_a_heading() -> Result<()> {
    let section = parse_text(
        "brief.md",
        "一二三四五六七八九十一二三四\n\n交接事项\n\n五六七八九十\n\n# 另一章\n\n结束".as_bytes(),
    )?;
    let chunks = ChunkBudget {
        max_tokens: 24,
        overlap: 5,
    }
    .split([section])?;
    assert_eq!(chunks[1].markdown, "交接事项\n\n五六七八九十");
    assert_eq!(chunks[2].markdown, "# 另一章\n\n结束");
    Ok(())
}

#[test]
fn oversized_table_headers_and_headings_do_not_expand_every_chunk() -> Result<()> {
    let wide = format!(
        "{}last\n{}needle\n",
        "column,".repeat(80),
        "value,".repeat(80)
    );
    let chunks = ChunkBudget::default().split([parse_text("wide.csv", wide.as_bytes())?])?;
    assert!(chunks.len() > 1);
    assert!(chunks.last().unwrap().markdown.contains("needle"));
    let heading = format!("# {}结尾\n\n{}", "汉".repeat(1000), "段".repeat(500));
    let chunks = ChunkBudget::default().split([parse_text("notes.md", heading.as_bytes())?])?;
    assert!(chunks.iter().any(|chunk| chunk.markdown.contains("结尾")));
    assert!(
        chunks
            .iter()
            .all(|chunk| chunk.section_path.as_ref().unwrap().chars().count() <= 384)
    );
    Ok(())
}

#[test]
fn csv_rechunking_preserves_trusted_cells_with_local_spans() -> Result<()> {
    let csv = format!(
        "district,date\n{}",
        (1..=30)
            .map(|day| format!("area{day:02},2026-04-{day:02}\n"))
            .collect::<String>()
    );
    let chunks = ChunkBudget::default().split([parse_text("votes.csv", csv.as_bytes())?])?;
    assert!(chunks.len() > 1);
    assert!(chunks.iter().all(|chunk| {
        matches!(
            chunk.structured_evidence,
            StructuredEvidence::TrustedCells(ref cells) if !cells.is_empty()
        )
    }));
    for chunk in chunks {
        let markdown_len = chunk.markdown.len();
        let StructuredEvidence::TrustedCells(cells) = chunk.structured_evidence else {
            panic!("structured CSV chunk lost trusted evidence");
        };
        assert!(
            cells
                .iter()
                .all(|cell| cell.source_span.end <= markdown_len),
            "cell span exceeds chunk markdown"
        );
        for cell in cells {
            assert_eq!(
                &chunk.markdown[cell.source_span.clone()],
                cell.value,
                "local span points to the wrong cell at row {}, column {}",
                cell.row,
                cell.column
            );
        }
    }
    Ok(())
}

#[test]
fn csv_window_that_splits_a_cell_remains_unverifiable() -> Result<()> {
    let csv = format!("key,value\nrow,{}\n", "x".repeat(2_000));
    let chunks = ChunkBudget::default().split([parse_text("wide.csv", csv.as_bytes())?])?;
    assert!(
        chunks
            .iter()
            .any(|chunk| { matches!(chunk.structured_evidence, StructuredEvidence::Unverifiable) })
    );
    Ok(())
}

#[test]
fn large_blocks_fit_the_budget_and_repeat_only_safe_context() -> Result<()> {
    let budget = ChunkBudget::default();
    let text = format!(
        "{}{}{}",
        "汉".repeat(334),
        "𠀀".repeat(50),
        "🙂".repeat(100)
    );
    let chunks = budget.split([parse_text("long.txt", text.as_bytes())?])?;
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].markdown.chars().count(), 384);
    assert_eq!(
        chunks[1].markdown,
        format!("{}{}", "𠀀".repeat(50), "🙂".repeat(100))
    );
    let budget = ChunkBudget {
        max_tokens: 48,
        overlap: 6,
    };
    let source = format!(
        "# Plan\n\n{}\n\n```rs\n{}\n```\n\n| A | B |\n| --- | --- |\n{}",
        "正文".repeat(20),
        "run();\n".repeat(30),
        "| 汉 | 字 |\n".repeat(20)
    );
    let chunks = budget.split([parse_text("plan.md", source.as_bytes())?])?;
    let mut code = 0;
    let mut rows = 0;
    for chunk in chunks {
        assert_eq!(chunk.section_path.as_deref(), Some("Plan"));
        if chunk.markdown.contains("run") {
            assert!(chunk.markdown.starts_with("```rs\n") && chunk.markdown.ends_with("\n```"));
            assert!(chunk.markdown.lines().count() <= 10);
            code += chunk.markdown.matches("run();").count();
        } else if chunk.markdown.contains('|') {
            assert!(chunk.markdown.starts_with("| A | B |\n| --- | --- |\n"));
            assert!(chunk.markdown.lines().count() <= 8);
            rows += chunk.markdown.matches("| 汉 | 字 |").count();
        }
    }
    assert_eq!((code, rows), (30, 20));
    Ok(())
}

#[test]
fn markdown_headings_scope_lists_fences_tables_and_source_locations() -> Result<()> {
    let manual = parse_text("manual.md", include_bytes!("fixtures/manual.md"))?;
    let slide = MarkdownSection {
        markdown: "# Contacts\n\nDispatch".into(),
        section_path: Some("Appendix".into()),
        locator: Locator::Slide(4),
        extraction_method: ExtractionMethod::Vlm,
        structured_evidence: super::StructuredEvidence::Plain,
    };
    let chunks = ChunkBudget::default().split([manual, slide])?;
    assert_eq!(
        chunks
            .iter()
            .map(|c| c.section_path.as_deref())
            .collect::<Vec<_>>(),
        [
            Some("Warehouse"),
            Some("Warehouse > Packing"),
            Some("Warehouse > Returns"),
            Some("Appendix > Contacts")
        ]
    );
    assert!(chunks[1].markdown.contains("- 核对订单\n- Verify seal"));
    assert!(
        chunks[1]
            .markdown
            .contains("```python\n# Not a heading\nprint('dispatch')\n```")
    );
    assert!(chunks[1].markdown.contains("| FOB-782-Q | 上海 |"));
    assert_eq!(chunks[3].locator, Locator::Slide(4));
    assert_eq!(chunks[3].extraction_method, ExtractionMethod::Vlm);
    Ok(())
}

#[test]
fn csv_records_and_literal_files_become_structured_markdown() -> Result<()> {
    let csv = parse_text("orders.CSV", include_bytes!("fixtures/orders.csv"))?;
    assert_eq!(
        csv.markdown,
        "| city | details |\n| --- | --- |\n| 上海 | pump, blue \\| green |\n| 東京 | part \"B\"<br>urgent |\n"
    );
    for (name, language, literal) in [
        ("build.yaml", "yaml", "# heading\nname: 中文"),
        ("config.json", "json", r#"{"contact":"李"}"#),
        ("job.py", "py", "# heading\nprint('````')"),
        ("main.rs", "rs", "fn main() {}"),
    ] {
        let section = parse_text(name, literal.as_bytes())?;
        let fence = if name == "job.py" { "`````" } else { "```" };
        assert_eq!(
            section.markdown,
            format!("{fence}{language}\n{literal}\n{fence}")
        );
    }
    Ok(())
}

#[test]
fn text_decodes_chinese_without_replacements_or_binary_fallback() -> Result<()> {
    for (fixture, expected) in [
        (&b"\xef\xbb\xbfhello\r\n"[..], "hello\n"),
        ("発注書\n東京".as_bytes(), "発注書\n東京"),
        (b"\xb6\xa9\xb5\xa5\xc9\xf3\xba\xcb", "订单审核"),
        (b"\xc0\xa9\xd5\xb9\x952\x826", "扩展𠀀"),
    ] {
        let section = parse_text("notes.txt", fixture)?;
        assert_eq!(section.markdown, expected);
        assert_eq!(section.extraction_method, ExtractionMethod::Parser);
    }
    for invalid in [b"a\0b".as_slice(), b"\xff", b"\x81", b"%PDF-1.7", b" \n"] {
        assert!(parse_text("notes.txt", invalid).is_err());
    }
    Ok(())
}
