use serde_json::{Value, json};
use std::fs;
#[cfg(feature = "docs")]
use std::io::Cursor;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
#[cfg(feature = "docs")]
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn run(root: &Path, args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tokenfold"))
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("TOKENFOLD_CONFIG_DIR", root.join("config"))
        .env("TOKENFOLD_DATA_DIR", root.join("data"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Err(err) = child.stdin.take().unwrap().write_all(input) {
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
    }
    child.wait_with_output().unwrap()
}

#[cfg(feature = "docs")]
const NOTE: &str = "consolidated maintenance records await warehouse worker confirmation after inventory reconciliation";

#[cfg(feature = "docs")]
fn workbook(state: &str, last: &str) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("[Content_Types].xml", opts).unwrap();
    write!(zip, r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
        <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
        <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
        <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
        </Types>"#).unwrap();
    let rel = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    for (path, kind, target) in [
        ("_rels/.rels", "officeDocument", "xl/workbook.xml"),
        (
            "xl/_rels/workbook.xml.rels",
            "worksheet",
            "worksheets/sheet1.xml",
        ),
    ] {
        zip.start_file(path, opts).unwrap();
        write!(
            zip,
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="rId1" Type="{rel}/{kind}" Target="{target}"/>
            </Relationships>"#
        )
        .unwrap();
    }
    let ns = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    zip.start_file("xl/workbook.xml", opts).unwrap();
    write!(
        zip,
        r#"<workbook xmlns="{ns}" xmlns:r="{rel}"><sheets>
        <sheet name="Records" sheetId="1" state="{state}" r:id="rId1"/>
        </sheets></workbook>"#
    )
    .unwrap();
    zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
    write!(zip,r#"<worksheet xmlns="{ns}"><sheetData>
        <row r="1"><c r="A1" t="inlineStr"><is><t>id</t></is></c><c r="B1" t="inlineStr"><is><t>description</t></is></c></row>"#).unwrap();
    for n in 2..34 {
        write!(zip,r#"<row r="{n}"><c r="A{n}"><v>{n}</v></c><c r="B{n}" t="inlineStr"><is><t>{NOTE}</t></is></c></row>"#).unwrap();
    }
    write!(zip, "{last}</sheetData></worksheet>").unwrap();
    zip.finish().unwrap().into_inner()
}

#[cfg(feature = "docs")]
#[test]
fn selected_sheet_round_trips_as_csv_and_refuses_unsafe_inputs_without_partial_output() {
    let root = std::env::temp_dir().join(format!("tf-sheet-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("fixture.xlsx");
    let args = [
        "sheet-csv",
        "--experimental",
        "--sheet",
        "Records",
        "fixture.xlsx",
    ];
    let input = workbook("visible", "");
    fs::write(&path, &input).unwrap();
    let csv = run(&root, &args, b"");
    assert!(csv.status.success(), "{csv:?}");
    let mut expected = String::from("id,description\n");
    for n in 2..34 {
        expected.push_str(&format!("{n},{NOTE}\n"));
    }
    assert_eq!(csv.stdout, expected.as_bytes());
    assert_eq!(fs::read(&path).unwrap(), input);
    let folded = run(
        &root,
        &[
            "compress",
            "--format",
            "text",
            "--enable",
            "table_fold",
            "--compressors",
            "table_fold",
            "--fidelity",
            "lossless",
        ],
        &csv.stdout,
    );
    assert!(folded.status.success(), "{folded:?}");
    assert!(folded.stdout.starts_with(b"__tf_nativefold1__\n"));
    let restored = run(&root, &["decode"], &folded.stdout);
    assert!(restored.status.success(), "{restored:?}");
    assert_eq!(restored.stdout, csv.stdout);

    let secret = "sk-TESTONLY0123456789abcdefghijkl";
    for (flags, bytes) in [
        (
            &["sheet-csv", "--sheet", "Records", "fixture.xlsx"][..],
            input.clone(),
        ),
        (
            &[
                "sheet-csv",
                "--experimental",
                "--sheet",
                "Missing",
                "fixture.xlsx",
            ][..],
            input,
        ),
        (&args[..], workbook("hidden", "")),
        (
            &args[..],
            workbook(
                "visible",
                &format!(
                    r#"<row r="34"><c r="A34"><v>34</v></c><c r="B34" t="inlineStr"><is><t>{secret}</t></is></c></row>"#
                ),
            ),
        ),
        (
            &args[..],
            workbook(
                "visible",
                r#"<row r="34"><c r="A34"><f>1+1</f><v>2</v></c></row>"#,
            ),
        ),
    ] {
        fs::write(&path, &bytes).unwrap();
        let err = run(&root, flags, b"");
        assert!(!err.status.success() && err.stdout.is_empty());
        let message = String::from_utf8_lossy(&err.stderr);
        assert!(!message.contains(NOTE) && !message.contains(secret));
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn document_estimates_use_supplied_page_counts_without_echoing_content() {
    let root = std::env::temp_dir().join(format!("tf-documents-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let input = br#"{"messages":[{"role":"user","content":[{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"private-opaque-data"}}]}]}"#;
    let args = [
        "inspect-documents",
        "--tokens-per-page",
        "100",
        "--pages",
        "2",
    ];
    let report = run(&root, &args, input);
    assert!(report.status.success(), "{report:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&report.stdout).unwrap(),
        json!({"document_count":1,"pdf_count":1,"pages":2,"tokens_per_page":100,"estimated_tokens":200})
    );
    let mut mismatch = args.to_vec();
    mismatch.extend(["--pages", "3"]);
    let err = run(&root, &mismatch, input);
    assert!(!err.status.success() && err.stdout.is_empty());
    for stream in [report.stderr, err.stderr] {
        assert!(!String::from_utf8_lossy(&stream).contains("private-opaque-data"));
    }
    fs::remove_dir_all(root).unwrap();
}
