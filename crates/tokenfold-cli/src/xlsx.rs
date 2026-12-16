//! Explicit projection of a single visible worksheet. Never extract files or evaluate cells.
use roxmltree::{Document, Node, ParsingOptions};
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use zip::ZipArchive;

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "invalid or unsupported XLSX workbook";
const LIMIT: &str = "XLSX size or shape limit exceeded";
const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PACKAGE: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const TYPES: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const MAX_BYTES: usize = 16 * 1024 * 1024;
const ROWS: usize = 4096;
const COLS: usize = 64;

fn parse(xml: &str) -> Result<Document<'_>> {
    Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 100_000,
            ..ParsingOptions::default()
        },
    )
    .map_err(|_| INVALID)
}

fn workbook(bytes: &[u8]) -> Result<HashMap<String, String>> {
    if bytes.len() > MAX_BYTES {
        return Err(LIMIT);
    }
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|_| INVALID)?;
    if zip.len() > 256
        || zip.offset() != 0
        || zip.has_duplicate_names()
        || zip.has_overlapping_entries().map_err(|_| INVALID)?
    {
        return Err(INVALID);
    }
    let mut parts = HashMap::new();
    let mut names = HashSet::new();
    let mut remaining = MAX_BYTES;
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|_| INVALID)?;
        let name = entry.name().map_err(|_| INVALID)?.into_owned();
        if name.contains(['\\', ':', '%', '\0'])
            || !name.is_ascii()
            || name.len() > 256
            || name
                .strip_suffix('/')
                .unwrap_or(&name)
                .split('/')
                .any(|s| matches!(s, "" | "." | ".."))
            || !names.insert(name.to_ascii_lowercase())
            || entry.is_symlink()
            || entry.encrypted()
        {
            return Err(INVALID);
        }
        if entry.is_dir() {
            continue;
        }
        // A narrow XML-only package excludes VBA, embedded objects and external links.
        if !entry.is_file()
            || !(name.ends_with(".xml") || name.ends_with(".rels"))
            || name.starts_with("xl/externalLinks/")
        {
            return Err(INVALID);
        }
        let size = entry.size();
        if size > remaining as u64 {
            return Err(LIMIT);
        }
        let mut xml = String::new();
        entry
            .take(size + 1)
            .read_to_string(&mut xml)
            .map_err(|_| INVALID)?;
        if xml.len() as u64 != size {
            return Err(INVALID);
        }
        remaining -= xml.len();
        if name.ends_with(".rels") {
            let doc = parse(&xml)?;
            let root = doc.root_element();
            if !root.has_tag_name((PACKAGE, "Relationships")) {
                return Err(INVALID);
            }
            let mut ids = HashSet::new();
            for rel in root.children().filter(Node::is_element) {
                if !rel.has_tag_name((PACKAGE, "Relationship"))
                    || !ids.insert(rel.attribute("Id").ok_or(INVALID)?)
                    || rel.attribute("TargetMode").unwrap_or("Internal") != "Internal"
                    || rel
                        .attribute("Target")
                        .ok_or(INVALID)?
                        .contains([':', '\\', '%'])
                    || rel
                        .attribute("Type")
                        .ok_or(INVALID)?
                        .ends_with("/externalLink")
                {
                    return Err(INVALID);
                }
            }
        }
        parts.insert(name, xml);
    }
    Ok(parts)
}

pub(super) fn to_csv(bytes: &[u8], sheet: &str) -> Result<String> {
    let parts = workbook(bytes)?;
    let part = |key: &str| parse(parts.get(key).ok_or(INVALID)?);
    let book = part("xl/workbook.xml")?;
    let root = book.root_element();
    if !root.has_tag_name((MAIN, "workbook")) || sheet.trim().is_empty() {
        return Err(INVALID);
    }
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    let mut selected = None;
    for tab in single(root, "sheets")?.children().filter(Node::is_element) {
        let name = tab.attribute("name").ok_or(INVALID)?;
        let id = tab.attribute((REL, "id")).ok_or(INVALID)?;
        if !tab.has_tag_name((MAIN, "sheet"))
            || !ids.insert(id)
            || !names.insert(name.to_lowercase())
        {
            return Err(INVALID);
        }
        if name == sheet && tab.attribute("state").unwrap_or("visible") == "visible" {
            selected = Some(id);
        }
    }
    let id = selected.ok_or("select an existing visible worksheet by exact name")?;
    let rels = part("xl/_rels/workbook.xml.rels")?;
    let rel = rels
        .root_element()
        .children()
        .find(|n| n.attribute("Id") == Some(id))
        .ok_or(INVALID)?;
    if rel.attribute("Type")
        != Some("http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet")
    {
        return Err(INVALID);
    }
    let target = rel.attribute("Target").ok_or(INVALID)?;
    let path = target.strip_prefix("/xl/").unwrap_or(target);
    if !path.starts_with("worksheets/") || !path.ends_with(".xml") {
        return Err(INVALID);
    }
    let path = format!("xl/{path}");
    let types = part("[Content_Types].xml")?;
    let mut overrides = HashMap::new();
    if !types.root_element().has_tag_name((TYPES, "Types")) {
        return Err(INVALID);
    }
    for item in types.root_element().children().filter(Node::is_element) {
        let mime = item.attribute("ContentType").ok_or(INVALID)?;
        if mime.to_ascii_lowercase().contains("macroenabled")
            || (item.has_tag_name((TYPES, "Override"))
                && overrides
                    .insert(item.attribute("PartName").ok_or(INVALID)?, mime)
                    .is_some())
        {
            return Err(INVALID);
        }
    }
    if overrides.get("/xl/workbook.xml")
        != Some(&"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml")
        || overrides.get(format!("/{path}").as_str())
            != Some(&"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml")
    {
        return Err(INVALID);
    }
    let shared = parts
        .get("xl/sharedStrings.xml")
        .map(|s| parse(s))
        .transpose()?;
    let mut strings = Vec::new();
    if let Some(doc) = &shared {
        if !doc.root_element().has_tag_name((MAIN, "sst")) {
            return Err(INVALID);
        }
        for item in doc.root_element().children().filter(Node::is_element) {
            if !item.has_tag_name((MAIN, "si")) {
                return Err(INVALID);
            }
            // Validate shared cells once, rejecting unsupported text only when referenced.
            strings.push(safe_text(item));
        }
    }
    let doc = part(&path)?;
    let root = doc.root_element();
    if !root.has_tag_name((MAIN, "worksheet"))
        || root.descendants().any(|n| {
            n.has_tag_name((MAIN, "mergeCells"))
                || (n.has_tag_name((MAIN, "col")) && hidden(n))
                || (n.has_tag_name((MAIN, "sheetFormatPr"))
                    && !matches!(n.attribute("zeroHeight"), None | Some("0" | "false")))
        })
    {
        return Err(INVALID);
    }
    render(single(root, "sheetData")?, &strings)
}

fn single<'a, 'i>(parent: Node<'a, 'i>, tag: &str) -> Result<Node<'a, 'i>> {
    let mut children = parent.children().filter(|n| n.has_tag_name((MAIN, tag)));
    let first = children.next().ok_or(INVALID)?;
    if children.next().is_some() {
        return Err(INVALID);
    }
    Ok(first)
}

fn hidden(n: Node<'_, '_>) -> bool {
    !matches!(n.attribute("hidden"), None | Some("0" | "false"))
}

fn text<'a>(node: Node<'a, '_>) -> Result<&'a str> {
    if node.children().any(|child| !child.is_text()) {
        return Err(INVALID);
    }
    Ok(node.text().unwrap_or(""))
}

fn child<'a, 'i>(parent: Node<'a, 'i>, tag: &str) -> Result<Node<'a, 'i>> {
    if parent.children().filter(Node::is_element).count() != 1 {
        return Err(INVALID);
    }
    single(parent, tag)
}

fn value<'a>(cell: Node<'a, '_>, strings: &[Result<&'a str>]) -> Result<&'a str> {
    let kind = cell.attribute("t").unwrap_or("n");
    if kind == "n" && !cell.has_children() {
        return Ok("");
    }
    match kind {
        "n" => {
            let n = text(child(cell, "v")?)?;
            if !n.parse::<f64>().is_ok_and(f64::is_finite) {
                return Err(INVALID);
            }
            Ok(n)
        }
        "b" => match text(child(cell, "v")?)? {
            "0" => Ok("FALSE"),
            "1" => Ok("TRUE"),
            _ => Err(INVALID),
        },
        "s" => {
            let i = text(child(cell, "v")?)?
                .parse::<usize>()
                .map_err(|_| INVALID)?;
            *strings.get(i).ok_or(INVALID)?
        }
        "inlineStr" => safe_text(child(cell, "is")?),
        _ => Err(INVALID),
    }
}

fn safe_text<'a>(node: Node<'a, '_>) -> Result<&'a str> {
    let s = text(child(node, "t")?)?;
    // CSV quoting alone does not prevent spreadsheet software from executing a formula.
    if s.trim_start()
        .starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠'])
        || s.chars().any(char::is_control)
        || s.contains("_x00")
    {
        return Err(INVALID);
    }
    Ok(s)
}

fn render(data: Node<'_, '_>, strings: &[Result<&str>]) -> Result<String> {
    let mut rows = Vec::new();
    let mut width = 0;
    let mut previous = 0;
    for row in data.children().filter(Node::is_element) {
        let r = row.attribute("r").ok_or(INVALID)?;
        let index = r.parse::<usize>().map_err(|_| INVALID)?;
        if !row.has_tag_name((MAIN, "row"))
            || hidden(row)
            || index <= previous
            || index > ROWS
            || r != index.to_string()
        {
            return Err(INVALID);
        }
        previous = index;
        let mut cells = Vec::new();
        for cell in row.children().filter(Node::is_element) {
            if !cell.has_tag_name((MAIN, "c")) {
                return Err(INVALID);
            }
            let letters = cell
                .attribute("r")
                .and_then(|v| v.strip_suffix(r))
                .ok_or(INVALID)?;
            if !(1..=2).contains(&letters.len()) || !letters.bytes().all(|b| b.is_ascii_uppercase())
            {
                return Err(INVALID);
            }
            let col = letters
                .bytes()
                .fold(0, |n, b| n * 26 + usize::from(b - b'A' + 1));
            if col <= cells.len() || col > COLS {
                return Err(LIMIT);
            }
            cells.resize(col - 1, "");
            cells.push(value(cell, strings)?);
        }
        width = width.max(cells.len());
        rows.resize_with(index - 1, Vec::new);
        rows.push(cells);
    }
    if width == 0 {
        return Err(INVALID);
    }
    let mut csv = String::new();
    for row in rows {
        let start = csv.len();
        for i in 0..width {
            if i > 0 {
                csv.push(',');
            }
            let v = row.get(i).copied().unwrap_or("");
            if v.len() > 65536 {
                return Err(LIMIT);
            }
            if v.contains([',', '"']) {
                csv.push('"');
                csv.push_str(&v.replace('"', "\"\""));
                csv.push('"');
            } else {
                csv.push_str(v);
            }
            if csv.len() - start > 65536 || csv.len() >= 8 * 1024 * 1024 {
                return Err(LIMIT);
            }
        }
        csv.push('\n');
    }
    Ok(csv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_strings_are_quoted_and_only_used_rejections_block_the_sheet() {
        let body = format!(
            r#"<sheetData xmlns="{MAIN}"><row r="1"><c r="B1" t="s"><v>0</v></c></row></sheetData>"#
        );
        let doc = parse(&body).unwrap();
        let data = doc.root_element();
        assert_eq!(
            render(data, &[Ok("say, \"yes\""), Err(INVALID)]).unwrap(),
            ",\"say, \"\"yes\"\"\"\n"
        );
        assert_eq!(render(data, &[Err(INVALID)]), Err(INVALID));
        assert_eq!(render(data, &[]), Err(INVALID));
    }
}
