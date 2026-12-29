//! Isolated spreadsheet preview (`xlsx`, `xlsm`, `ods`, `xls`) inside
//! `folderfox-preview-worker`.
//!
//! Reads with `craft-xlsx`, `craft-ods`, and `craft-xls`, bounds every sheet
//! to the preview's row/column/cell caps, formats numbers with the same
//! spreadsheet number-format engine as the host, and returns structured cell
//! data so the host can render styles without parsing untrusted files.

use crate::numfmt::{Locale, builtin, format as format_number, general};
use std::collections::HashMap;
use std::io::{Cursor, Read as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use folderfox_preview_protocol::{ErrorCode, SheetAlign, SheetCell, SheetData, SheetMeta, SheetResult};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;

const MAX_ROWS: usize = 200;
const MAX_COLS: usize = 30;
const MAX_SHEETS: usize = 10;
const MAX_CELL_CHARS: usize = 300;
/// Largest XML part we are willing to inflate for the legacy ODS fallback.
const MAX_PART: u64 = 96 << 20;
/// Largest workbook read whole into memory for the preview.
const MAX_WORKBOOK: u64 = 128 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetError {
    pub code: ErrorCode,
    pub message: String,
}

impl SheetError {
    fn corrupt(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::Corrupt, message: message.into() }
    }

    fn limit(message: impl Into<String>) -> Self {
        Self { code: ErrorCode::LimitExceeded, message: message.into() }
    }
}

impl std::fmt::Display for SheetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SheetError {}

fn damaged() -> SheetError {
    SheetError::corrupt("файл повреждён или не поддерживается")
}

fn broken_office() -> SheetError {
    SheetError::corrupt("Файл повреждён или это не документ Office")
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CellStyle {
    bold: bool,
    italic: bool,
    color: Option<u32>,
    fill: Option<u32>,
    align: SheetAlign,
    number: bool,
}

#[derive(Clone, Debug, Default)]
struct RawSheet {
    name: String,
    rows: Vec<Vec<String>>,
    styles: Vec<Vec<CellStyle>>,
    widths: Vec<f32>,
    truncated: bool,
}

impl RawSheet {
    fn into_data(self) -> SheetData {
        let RawSheet { name, rows, styles, widths, truncated } = self;
        let mut out_rows = Vec::with_capacity(rows.len());
        for (r, texts) in rows.into_iter().enumerate() {
            let mut cells = Vec::with_capacity(texts.len());
            for (c, text) in texts.into_iter().enumerate() {
                let style = styles.get(r).and_then(|s| s.get(c)).copied().unwrap_or_default();
                cells.push(SheetCell {
                    text,
                    align: style.align,
                    bold: style.bold,
                    italic: style.italic,
                    color: style.color,
                    fill: style.fill,
                    number: style.number,
                });
            }
            out_rows.push(cells);
        }
        SheetData { name, rows: out_rows, widths, truncated }
    }
}

fn truncate_chars(s: &mut String, max: usize) -> bool {
    if s.chars().count() > max {
        *s = s.chars().take(max).collect::<String>() + "…";
        true
    } else {
        false
    }
}

fn normalize_rows(rows: Vec<Vec<String>>) -> Vec<Vec<String>> {
    crate::spreadsheet::normalize_rows(rows, MAX_ROWS, MAX_COLS)
}

fn normalize_styles(rows_len: usize, cols: usize, mut styles: Vec<Vec<CellStyle>>) -> Vec<Vec<CellStyle>> {
    styles.truncate(rows_len);
    styles.resize_with(rows_len, Vec::new);
    for s in &mut styles {
        s.resize(cols, CellStyle::default());
    }
    styles
}

// --------------------------------------------------------------------- XML / zip helpers

fn reader(s: &str) -> Reader<&[u8]> {
    Reader::from_str(s)
}

fn attr(e: &BytesStart, local: &str) -> Option<String> {
    e.attributes().flatten().find(|a| a.key.local_name().as_ref() == local).map(|a| {
        a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map(|v| v.into_owned())
            .unwrap_or_else(|_| a.value.to_string())
    })
}

fn txt(t: &quick_xml::events::BytesText) -> String {
    t.xml10_content().into_owned()
}

fn entity(r: &quick_xml::events::BytesRef) -> String {
    let whole = format!("&{};", &**r);
    quick_xml::escape::unescape(&whole).map(|s| s.into_owned()).unwrap_or(whole)
}

fn zip_part(bytes: &[u8], name: &str, cap: u64) -> Option<String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let mut entry = archive.by_name(name).ok()?;
    if entry.size() > cap {
        return None;
    }
    let mut buf = Vec::new();
    let mut limited = (&mut entry).take(cap + 1);
    limited.read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > cap {
        return None;
    }
    String::from_utf8(buf).ok()
}

/// Core properties from `docProps/core.xml` (OOXML) or `meta.xml` (ODF).
fn core_meta(bytes: &[u8], odf: bool) -> SheetMeta {
    let name = if odf { "meta.xml" } else { "docProps/core.xml" };
    let Some(xml) = zip_part(bytes, name, 1 << 20) else { return SheetMeta::default() };
    let mut r = reader(&xml);
    let (mut cur, mut text) = (String::new(), String::new());
    let (mut title, mut author, mut modby, mut date) =
        (Option::<String>::None, Option::<String>::None, Option::<String>::None, Option::<String>::None);
    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Start(e) => {
                cur = e.local_name().as_ref().to_string();
                text.clear();
            }
            Event::Text(t) => text.push_str(&txt(&t)),
            Event::GeneralRef(r) => text.push_str(&entity(&r)),
            Event::End(_) => {
                let v = std::mem::take(&mut text).trim().to_string();
                let tag = std::mem::take(&mut cur);
                if v.is_empty() {
                    continue;
                }
                match (odf, tag.as_str()) {
                    (_, "title") => title = Some(v),
                    (false, "creator") | (true, "initial-creator") => author = Some(v),
                    (false, "lastModifiedBy") | (true, "creator") => modby = Some(v),
                    (false, "modified") | (true, "date") => date = Some(v),
                    _ => {}
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    SheetMeta { title, author, modified_by: modby, modified: date }
}

// -------------------------------------------------------------------- xlsx

fn width_px(chars: f64) -> f32 {
    ((chars * 7.0 + 5.0) as f32).clamp(24.0, 480.0)
}

struct XfLook {
    code: Option<String>,
    style: CellStyle,
}

fn looks(styles: &craft_xlsx::Styles, loc: Locale) -> Vec<XfLook> {
    use craft_xlsx::{Fill, HAlign, Pattern};
    let palette: &[u32] = if styles.indexed_colors.is_empty() { &craft_xlsx::DEFAULT_PALETTE } else { &styles.indexed_colors };
    let mut codes: HashMap<u32, &str> = HashMap::new();
    for (id, code) in &styles.num_fmts {
        codes.entry(*id).or_insert(code.as_str());
    }
    styles
        .cell_xfs
        .iter()
        .map(|xf| {
            let code = codes
                .get(&xf.num_fmt_id)
                .map(|c| c.to_string())
                .or_else(|| builtin(xf.num_fmt_id, loc).map(str::to_string))
                .filter(|c| !c.eq_ignore_ascii_case("general"));
            let font = styles.fonts.get(xf.font_id as usize);
            let fill = match styles.fills.get(xf.fill_id as usize) {
                Some(Fill::Pattern(p)) if p.pattern.is_some_and(|p| p != Pattern::None) => {
                    Some(p.fg.and_then(|c| c.rgb(palette)).unwrap_or(0xD9D9D9))
                }
                Some(Fill::Gradient(g)) => g.stops.first().and_then(|(_, c)| c.rgb(palette)),
                _ => None,
            };
            let align = match xf.alignment.as_ref().and_then(|a| a.horizontal) {
                Some(HAlign::Left) => SheetAlign::Left,
                Some(HAlign::Center | HAlign::CenterAcross) => SheetAlign::Center,
                Some(HAlign::Right) => SheetAlign::Right,
                _ => SheetAlign::Auto,
            };
            let style = CellStyle {
                bold: font.and_then(|f| f.bold).unwrap_or(false),
                italic: font.and_then(|f| f.italic).unwrap_or(false),
                color: font.and_then(|f| f.color).and_then(|c| c.rgb(palette)),
                fill,
                align,
                number: false,
            };
            XfLook { code, style }
        })
        .collect()
}

fn cell_view(
    cell: &craft_xlsx::Cell,
    strings: &[craft_xlsx::StringItem],
    date_1904: bool,
    looks: &[XfLook],
    loc: Locale,
) -> (String, CellStyle) {
    use craft_xlsx::Value;
    let look = looks.get(cell.style as usize);
    let mut style = look.map(|l| l.style).unwrap_or_default();
    let text = match cell.value.resolve(strings, date_1904) {
        Value::Empty => match &cell.formula {
            Some(f) if !f.text.is_empty() => format!("={}", f.text),
            _ => String::new(),
        },
        Value::Number(n) => {
            style.number = true;
            match look.and_then(|l| l.code.as_deref()) {
                Some(code) => format_number(n, code, date_1904, loc),
                None => general(n, loc),
            }
        }
        Value::Text(t) => t.to_string(),
        Value::Bool(b) => (if b { "TRUE" } else { "FALSE" }).to_string(),
        Value::Error(e) => {
            style.align = SheetAlign::Center;
            e.as_str().to_string()
        }
    };
    (text, style)
}

fn xlsx(bytes: &[u8], loc: Locale) -> Result<(Vec<RawSheet>, usize), SheetError> {
    use craft_xlsx::{Limits, Package, SheetKind, Visibility};
    let mut limits = Limits::default();
    limits.package.max_entries = 20_000;
    limits.package.max_part = 64 << 20;
    limits.package.max_total = 256 << 20;
    limits.package.max_work = 256 << 20;
    limits.xml.max_input = 64 << 20;
    let mut package = Package::open(bytes, &limits).map_err(|_| broken_office())?;
    let workbook = package.workbook().map_err(|_| broken_office())?;
    let invalid = |e| match e {
        craft_xlsx::Error::TooLarge(_) => SheetError::limit("Книга слишком большая для просмотра"),
        _ => broken_office(),
    };
    let strings = crate::spreadsheet::strings(&mut package).map_err(invalid)?;
    let looks = crate::spreadsheet::styles(&mut package).map_err(invalid)?.map(|s| looks(&s, loc)).unwrap_or_default();
    let entries: Vec<_> = workbook
        .sheets
        .iter()
        .filter(|e| e.kind == SheetKind::Worksheet && e.visibility == Visibility::Visible && e.part.is_some())
        .collect();
    let total = entries.len();
    let total_clipped = total > MAX_SHEETS;
    let mut sheets = Vec::new();
    for entry in entries.into_iter().take(MAX_SHEETS) {
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut styles: Vec<Vec<CellStyle>> = Vec::new();
        let mut clipped = total_clipped;
        let read = package.sheet(entry, |row| {
            let r = row.index as usize;
            if r >= MAX_ROWS {
                clipped = true;
                return Err(craft_xlsx::Error::TooLarge("preview rows".into()));
            }
            for cell in &row.cells {
                let c = cell.at.col as usize;
                if c >= MAX_COLS {
                    clipped = true;
                    continue;
                }
                crate::spreadsheet::check_string(&cell.value, &strings)?;
                if cell.style != 0 && cell.style as usize >= looks.len() {
                    return Err(craft_xlsx::Error::Invalid(format!("missing cell style {}", cell.style)));
                }
                let (mut text, style) = cell_view(cell, &strings, workbook.date_1904, &looks, loc);
                if truncate_chars(&mut text, MAX_CELL_CHARS) {
                    clipped = true;
                }
                if text.is_empty() && style.fill.is_none() {
                    continue;
                }
                if rows.len() <= r {
                    rows.resize_with(r + 1, Vec::new);
                    styles.resize_with(r + 1, Vec::new);
                }
                if rows[r].len() <= c {
                    rows[r].resize(c + 1, String::new());
                    styles[r].resize(c + 1, CellStyle::default());
                }
                rows[r][c] = text;
                styles[r][c] = style;
            }
            Ok(())
        });
        let widths = match read {
            Ok(part) if part.damaged.is_some() => return Err(broken_office()),
            Ok(part) => {
                let mut w: Vec<f32> = Vec::new();
                for col in &part.columns {
                    for c in col.first..=col.last.min(MAX_COLS as u32 - 1) {
                        let c = c as usize;
                        if w.len() <= c {
                            w.resize(c + 1, -1.0);
                        }
                        w[c] = if col.hidden { 0.0 } else { col.width.map_or(-1.0, width_px) };
                    }
                }
                w
            }
            Err(craft_xlsx::Error::TooLarge(_)) => {
                clipped = true;
                Vec::new()
            }
            Err(_) => return Err(broken_office()),
        };
        let rows = normalize_rows(rows);
        let cols = rows.first().map_or(0, Vec::len);
        let styles = normalize_styles(rows.len(), cols, styles);
        sheets.push(RawSheet { name: entry.name.clone(), rows, styles, widths, truncated: clipped });
    }
    if sheets.is_empty() {
        return Err(SheetError::corrupt("В книге нет листов"));
    }
    Ok((sheets, total))
}

// --------------------------------------------------------------------- ods

fn ods_cell_text(cell: &craft_ods::Cell, loc: Locale) -> String {
    if !cell.text.is_empty() {
        return cell.text.clone();
    }
    match cell.value() {
        Some(craft_ods::Value::Number(n)) => general(n, loc),
        Some(craft_ods::Value::Bool(b)) => (if b { "TRUE" } else { "FALSE" }).to_string(),
        Some(craft_ods::Value::Text(t)) => t.to_string(),
        Some(craft_ods::Value::Error(e)) => e.as_str().to_string(),
        Some(craft_ods::Value::Empty) | None => String::new(),
    }
}

fn ods(bytes: &[u8], loc: Locale) -> Result<(Vec<RawSheet>, usize), SheetError> {
    let mut opts = craft_ods::Options::default();
    opts.package.max_entries = 20_000;
    opts.package.max_entry = 64 << 20;
    opts.package.max_total = 256 << 20;
    opts.max_cells = 200_000;
    opts.max_text = 32 << 20;
    opts.max_cell_text = 64 << 10;
    let wb = match craft_ods::read(bytes, &opts) {
        Ok(wb) => wb,
        Err(craft_ods::Error::TooLarge(_)) => {
            return Err(SheetError::limit("Книга слишком большая для просмотра"));
        }
        Err(_) => return ods_legacy(bytes),
    };
    let total = wb.sheets.len();
    let truncated = wb.text_truncated || total > MAX_SHEETS;
    let mut sheets = Vec::new();
    for s in wb.sheets.into_iter().take(MAX_SHEETS) {
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut styles: Vec<Vec<CellStyle>> = Vec::new();
        let mut clipped = truncated;
        for (at, cell) in &s.cells {
            let r = at.row as usize;
            let c = at.col as usize;
            if r >= MAX_ROWS || c >= MAX_COLS {
                clipped = true;
                continue;
            }
            let mut text = ods_cell_text(cell, loc);
            if truncate_chars(&mut text, MAX_CELL_CHARS) {
                clipped = true;
            }
            if text.is_empty() {
                continue;
            }
            if rows.len() <= r {
                rows.resize_with(r + 1, Vec::new);
                styles.resize_with(r + 1, Vec::new);
            }
            if rows[r].len() <= c {
                rows[r].resize(c + 1, String::new());
                styles[r].resize(c + 1, CellStyle::default());
            }
            rows[r][c] = text;
            styles[r][c] = CellStyle::default();
        }
        let rows = normalize_rows(rows);
        let cols = rows.first().map_or(0, Vec::len);
        let styles = normalize_styles(rows.len(), cols, styles);
        sheets.push(RawSheet { name: s.name, rows, styles, widths: Vec::new(), truncated: clipped });
    }
    if sheets.is_empty() {
        return Err(SheetError::corrupt("В книге нет листов"));
    }
    Ok((sheets, total))
}

fn rep(e: &BytesStart, name: &str) -> usize {
    attr(e, name).and_then(|s| s.parse::<usize>().ok()).unwrap_or(1).max(1)
}

/// Legacy ODF-sheet reader kept as a fallback for documents the stricter
/// `craft-ods` package check rejects (for example a package without `mimetype`).
fn ods_legacy(bytes: &[u8]) -> Result<(Vec<RawSheet>, usize), SheetError> {
    let xml = zip_part(bytes, "content.xml", MAX_PART).ok_or_else(broken_office)?;
    let mut r = reader(&xml);
    let mut sheets: Vec<RawSheet> = Vec::new();
    let mut total = 0;
    let mut sheet = RawSheet::default();
    let mut table_depth = 0usize;
    let mut row: Vec<String> = Vec::new();
    let mut row_rep = 1usize;
    let mut cell = String::new();
    let mut cell_rep = 1usize;
    let mut in_cell = false;
    let mut para = String::new();
    let mut para_depth = 0usize;

    let end_cell = |cell: &mut String, cell_rep: usize, row: &mut Vec<String>| -> bool {
        let mut v = std::mem::take(cell);
        let mut clipped = truncate_chars(&mut v, MAX_CELL_CHARS);
        let n = if v.is_empty() { cell_rep.min(1) } else { cell_rep };
        for _ in 0..n {
            if row.len() >= MAX_COLS {
                clipped = true;
                break;
            }
            row.push(v.clone());
        }
        if v.is_empty() && cell_rep > 1 && row.len() < MAX_COLS {
            let pad = (cell_rep - 1).min(MAX_COLS - row.len());
            row.extend(std::iter::repeat_n(String::new(), pad));
            if pad < cell_rep - 1 {
                clipped = true;
            }
        }
        clipped
    };

    let finish_row = |row: &mut Vec<String>, row_rep: usize, sheet: &mut RawSheet| -> bool {
        crate::spreadsheet::repeat_row(&mut sheet.rows, row, row_rep, MAX_ROWS)
    };

    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Start(e) => match e.name().local_name().as_ref() {
                "p" | "h" => {
                    if para_depth == 0 {
                        para.clear();
                    }
                    para_depth += 1;
                }
                "tab" if para_depth > 0 => para.push('\t'),
                "line-break" if para_depth > 0 => para.push('\n'),
                "s" if para_depth > 0 => para.extend(std::iter::repeat_n(' ', rep(&e, "c").min(64))),
                "table" => {
                    table_depth += 1;
                    if table_depth == 1 {
                        sheet = RawSheet {
                            name: attr(&e, "name").unwrap_or_default(),
                            ..RawSheet::default()
                        };
                    }
                }
                "table-row" if table_depth == 1 => {
                    row.clear();
                    row_rep = rep(&e, "number-rows-repeated");
                }
                "table-cell" | "covered-table-cell" if table_depth == 1 => {
                    cell.clear();
                    cell_rep = rep(&e, "number-columns-repeated");
                    in_cell = true;
                }
                _ => {}
            },
            Event::Empty(e) => match e.name().local_name().as_ref() {
                "p" | "h" => {
                    if para_depth == 0 && in_cell {
                        if !cell.is_empty() {
                            cell.push('\n');
                        }
                    }
                }
                "tab" if para_depth > 0 => para.push('\t'),
                "line-break" if para_depth > 0 => para.push('\n'),
                "s" if para_depth > 0 => para.extend(std::iter::repeat_n(' ', rep(&e, "c").min(64))),
                "table" if table_depth == 0 => {
                    total += 1;
                    if sheets.len() < MAX_SHEETS {
                        sheets.push(RawSheet {
                            name: attr(&e, "name").unwrap_or_default(),
                            ..RawSheet::default()
                        });
                    }
                }
                "table-row" if table_depth == 1 => {
                    let mut empty_row = Vec::new();
                    let r_rep = rep(&e, "number-rows-repeated");
                    if finish_row(&mut empty_row, r_rep, &mut sheet) {
                        sheet.truncated = true;
                    }
                }
                "table-cell" | "covered-table-cell" if table_depth == 1 && !in_cell => {
                    let mut empty_cell = String::new();
                    let c_rep = rep(&e, "number-columns-repeated");
                    if end_cell(&mut empty_cell, c_rep, &mut row) {
                        sheet.truncated = true;
                    }
                }
                _ => {}
            },
            Event::End(e) => match e.name().local_name().as_ref() {
                "p" | "h" if para_depth > 0 => {
                    para_depth -= 1;
                    if para_depth == 0 {
                        let line = std::mem::take(&mut para);
                        if in_cell {
                            if !cell.is_empty() {
                                cell.push('\n');
                            }
                            cell.push_str(&line);
                        }
                    }
                }
                "table-cell" | "covered-table-cell" if table_depth == 1 && in_cell => {
                    in_cell = false;
                    if end_cell(&mut cell, cell_rep, &mut row) {
                        sheet.truncated = true;
                    }
                }
                "table-row" if table_depth == 1 => {
                    if finish_row(&mut row, row_rep, &mut sheet) {
                        sheet.truncated = true;
                    }
                }
                "table" if table_depth > 0 => {
                    table_depth -= 1;
                    if table_depth == 0 {
                        total += 1;
                        let rows = normalize_rows(std::mem::take(&mut sheet.rows));
                        let cols = rows.first().map_or(0, Vec::len);
                        let styles = normalize_styles(rows.len(), cols, Vec::new());
                        if sheets.len() < MAX_SHEETS {
                            let mut done = std::mem::take(&mut sheet);
                            done.rows = rows;
                            done.styles = styles;
                            sheets.push(done);
                        } else {
                            sheet = RawSheet::default();
                        }
                    }
                }
                _ => {}
            },
            Event::Text(t) if para_depth > 0 => para.push_str(&txt(&t)),
            Event::GeneralRef(r) if para_depth > 0 => para.push_str(&entity(&r)),
            Event::Eof => break,
            _ => {}
        }
    }
    if sheets.is_empty() {
        return Err(SheetError::corrupt("В книге нет листов"));
    }
    if total > sheets.len() {
        for sheet in &mut sheets {
            sheet.truncated = true;
        }
    }
    Ok((sheets, total))
}

// --------------------------------------------------------------------- xls

fn xls_style(fmt: Option<&craft_xls::CellFormat>) -> CellStyle {
    use craft_xls::{HAlign, Pattern};
    let Some(f) = fmt else { return CellStyle::default() };
    let color = match f.font.color {
        craft_xls::Color::Rgb(c) => Some(c),
        craft_xls::Color::Auto => None,
    };
    let fill = if f.fill.pattern != Pattern::None {
        match f.fill.fg {
            craft_xls::Color::Rgb(c) => Some(c),
            craft_xls::Color::Auto => Some(0xD9D9D9),
        }
    } else {
        None
    };
    let align = match f.align.h {
        HAlign::Left => SheetAlign::Left,
        HAlign::Center | HAlign::CenterAcross => SheetAlign::Center,
        HAlign::Right => SheetAlign::Right,
        _ => SheetAlign::Auto,
    };
    CellStyle { bold: f.font.bold, italic: f.font.italic, color, fill, align, number: false }
}

fn xls_cell_text(
    cell: &craft_xls::Cell,
    fmt: Option<&craft_xls::CellFormat>,
    date_1904: bool,
    loc: Locale,
) -> (String, bool) {
    use craft_xls::Value;
    match &cell.value {
        Value::Empty => match &cell.formula {
            Some(f) if !f.text.is_empty() => (format!("={}", f.text), false),
            _ => (String::new(), false),
        },
        Value::Number(n) => {
            let code = fmt
                .map(|f| f.number_format.as_str())
                .filter(|c| !c.eq_ignore_ascii_case("general"));
            let text = match code {
                Some(code) => format_number(*n, code, date_1904, loc),
                None => general(*n, loc),
            };
            (text, true)
        }
        Value::Text(t) => (t.to_string(), false),
        Value::Bool(b) => ((if *b { "TRUE" } else { "FALSE" }).to_string(), false),
        Value::Error(e) => (e.as_str().to_string(), false),
    }
}

fn xls(bytes: &[u8], loc: Locale) -> Result<(Vec<RawSheet>, usize), SheetError> {
    let mut limits = craft_xls::Limits::default();
    limits.max_records = 2_000_000;
    limits.max_cells = 200_000;
    limits.max_text = 32 << 20;
    let read = craft_xls::read_with(bytes, limits).map_err(|e| match e {
        craft_xls::Error::TooLarge(_) => SheetError::limit("Книга слишком большая для просмотра"),
        _ => broken_office(),
    })?;
    let craft_xls::Workbook { date_1904, sheets: all_sheets, formats, .. } = read.workbook;
    let total = all_sheets.iter().filter(|s| s.visibility == craft_xls::Visibility::Visible).count();
    let total_clipped = total > MAX_SHEETS;
    let mut sheets = Vec::new();
    for s in all_sheets.into_iter().filter(|s| s.visibility == craft_xls::Visibility::Visible).take(MAX_SHEETS) {
        let name = s.name.clone();
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut styles: Vec<Vec<CellStyle>> = Vec::new();
        let mut clipped = total_clipped;
        for (at, cell) in &s.cells {
            let r = at.row as usize;
            let c = at.col as usize;
            if r >= MAX_ROWS || c >= MAX_COLS {
                clipped = true;
                continue;
            }
            let fmt_idx = cell
                .format
                .or_else(|| s.rows.get(&at.row).and_then(|row| row.format))
                .or_else(|| s.columns.get(&(at.col as u16)).and_then(|col| col.format));
            let fmt = fmt_idx.and_then(|i| formats.get(i as usize));
            let mut style = xls_style(fmt);
            let (mut text, number) = xls_cell_text(cell, fmt, date_1904, loc);
            if number {
                style.number = true;
            }
            if truncate_chars(&mut text, MAX_CELL_CHARS) {
                clipped = true;
            }
            if text.is_empty() && style.fill.is_none() {
                continue;
            }
            if rows.len() <= r {
                rows.resize_with(r + 1, Vec::new);
                styles.resize_with(r + 1, Vec::new);
            }
            if rows[r].len() <= c {
                rows[r].resize(c + 1, String::new());
                styles[r].resize(c + 1, CellStyle::default());
            }
            rows[r][c] = text;
            styles[r][c] = style;
        }
        let mut widths: Vec<f32> = Vec::new();
        for (col, info) in &s.columns {
            let c = *col as usize;
            if c >= MAX_COLS {
                continue;
            }
            if widths.len() <= c {
                widths.resize(c + 1, -1.0);
            }
            widths[c] = if info.hidden {
                0.0
            } else if info.custom_width || info.width > 0 {
                width_px(f64::from(info.width) / 256.0)
            } else {
                -1.0
            };
        }
        let rows = normalize_rows(rows);
        let cols = rows.first().map_or(0, Vec::len);
        let styles = normalize_styles(rows.len(), cols, styles);
        sheets.push(RawSheet { name, rows, styles, widths, truncated: clipped });
    }
    if sheets.is_empty() {
        return Err(SheetError::corrupt("В книге нет листов"));
    }
    Ok((sheets, total))
}

// ------------------------------------------------------------------ entry

/// Reads a spreadsheet (`xlsx`, `xlsm`, `ods`, `xls`) into structured sheets.
pub fn read(path: &Path, ext: &str, decimal_comma: bool) -> Result<SheetResult, SheetError> {
    let result = catch_unwind(AssertUnwindSafe(|| read_inner(path, ext, decimal_comma)));
    result.unwrap_or_else(|_| Err(damaged()))
}

fn read_inner(path: &Path, ext: &str, decimal_comma: bool) -> Result<SheetResult, SheetError> {
    let bytes = crate::regular::read(path, MAX_WORKBOOK).map_err(|e| match e.kind() {
        std::io::ErrorKind::FileTooLarge => SheetError::limit("Книга слишком большая для просмотра"),
        _ => SheetError::corrupt(e.to_string()),
    })?;
    let loc = if decimal_comma { Locale::RU } else { Locale::EN };
    let ext = ext.to_ascii_lowercase();
    let (raw, total, core) = match ext.as_str() {
        "xlsx" | "xlsm" => {
            let (sheets, total) = xlsx(&bytes, loc)?;
            (sheets, total, core_meta(&bytes, false))
        }
        "ods" => {
            let (sheets, total) = ods(&bytes, loc)?;
            (sheets, total, core_meta(&bytes, true))
        }
        "xls" => {
            let (sheets, total) = xls(&bytes, loc)?;
            (sheets, total, SheetMeta::default())
        }
        _ => return Err(SheetError::corrupt("Неподдерживаемый формат документа")),
    };
    if raw.is_empty() {
        return Err(SheetError::corrupt("В книге нет листов"));
    }
    let sheets = raw.into_iter().map(RawSheet::into_data).collect();
    Ok(SheetResult { sheets, total_sheets: total, meta: core })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn make_xlsx(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut cursor);
            let opts = zip::write::SimpleFileOptions::default();
            for (name, body) in entries {
                w.start_file(*name, opts).unwrap();
                w.write_all(body.as_bytes()).unwrap();
            }
            w.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn xlsx_cells_and_styles() {
        const S: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
        const R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        const P: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
        let types = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#;
        let root_rels = format!(r#"<Relationships xmlns="{P}"><Relationship Id="rId1" Type="{R}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#);
        let wb = format!(r#"<workbook xmlns="{S}" xmlns:r="{R}"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#);
        let wb_rels = format!(
            r#"<Relationships xmlns="{P}"><Relationship Id="rId1" Type="{R}/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="{R}/sharedStrings" Target="sharedStrings.xml"/><Relationship Id="rId3" Type="{R}/styles" Target="styles.xml"/></Relationships>"#
        );
        let sst = format!(r#"<sst xmlns="{S}"><si><t>Имя</t></si><si><r><t>A</t></r><r><t>B</t></r></si></sst>"#);
        let styles = format!(
            r#"<styleSheet xmlns="{S}"><numFmts count="1"><numFmt numFmtId="164" formatCode="dd.mm.yyyy"/></numFmts><fonts><font/><font><b/></font></fonts><fills><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FFFFFF00"/></patternFill></fill></fills><cellXfs><xf numFmtId="0" fontId="0" fillId="0"/><xf numFmtId="164" fontId="0" fillId="0"/><xf numFmtId="10" fontId="1" fillId="2"/></cellXfs></styleSheet>"#
        );
        let sheet = format!(
            r#"<worksheet xmlns="{S}"><cols><col min="2" max="2" width="20" customWidth="1"/></cols><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="inlineStr"><is><t>in</t></is></c></row><row r="3"><c r="B3"><v>42</v></c><c r="C3" s="1"><v>46027</v></c><c r="D3" t="b"><v>1</v></c><c r="E3" t="s"><v>1</v></c><c r="F3" s="2"><v>0.256</v></c><c r="G3"><f>1+1</f></c></row></sheetData></worksheet>"#
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.xlsx");
        let bytes = make_xlsx(&[
            ("[Content_Types].xml", types),
            ("_rels/.rels", &root_rels),
            ("xl/workbook.xml", &wb),
            ("xl/_rels/workbook.xml.rels", &wb_rels),
            ("xl/sharedStrings.xml", &sst),
            ("xl/styles.xml", &styles),
            ("xl/worksheets/sheet1.xml", &sheet),
        ]);
        std::fs::write(&path, bytes).unwrap();
        let out = read(&path, "xlsx", true).unwrap();
        assert_eq!(out.total_sheets, 1);
        let s = &out.sheets[0];
        assert_eq!(s.name, "Data");
        assert_eq!(s.rows.len(), 3);
        assert_eq!(s.rows[0][0].text, "Имя");
        assert_eq!(s.rows[0][2].text, "in");
        assert_eq!(s.rows[2][1].text, "42");
        assert_eq!(s.rows[2][2].text, "05.01.2026");
        assert_eq!(s.rows[2][3].text, "TRUE");
        assert_eq!(s.rows[2][4].text, "AB");
        assert!(s.rows[2][5].text.starts_with("25") && s.rows[2][5].text.ends_with('%'), "{}", s.rows[2][5].text);
        assert_eq!(s.rows[2][6].text, "=1+1");
        let pct = &s.rows[2][5];
        assert!(pct.bold && pct.number);
        assert_eq!(pct.fill, Some(0xFFFF00));
        assert!(s.rows[2][1].number && !s.rows[0][0].number);
        assert_eq!(s.widths.get(1).copied(), Some(145.0));

        for (strings, formatting) in [("<sst><si>", styles.as_str()), (sst.as_str(), "<styleSheet><broken></styleSheet>"), ("<sst/>", styles.as_str())] {
            let damaged = make_xlsx(&[
                ("[Content_Types].xml", types),
                ("_rels/.rels", &root_rels),
                ("xl/workbook.xml", &wb),
                ("xl/_rels/workbook.xml.rels", &wb_rels),
                ("xl/sharedStrings.xml", strings),
                ("xl/styles.xml", formatting),
                ("xl/worksheets/sheet1.xml", &sheet),
            ]);
            assert!(xlsx(&damaged, Locale::EN).is_err(), "{strings:?} {formatting:?}");
        }
    }

    #[test]
    fn ods_legacy_counts_all_sheets_but_limits_the_preview() {
        let xml = format!("<root>{}</root>", "<table/><table></table>".repeat(MAX_SHEETS));
        let (sheets, total) = ods_legacy(&make_xlsx(&[("content.xml", &xml)])).unwrap();
        assert_eq!(total, MAX_SHEETS * 2);
        assert_eq!(sheets.len(), MAX_SHEETS);
        assert!(sheets.iter().all(|s| s.truncated));
    }

    #[test]
    fn ods_legacy_keeps_repeated_blank_rows() {
        let xml = r#"<table:table xmlns:table="t" xmlns:text="x" table:name="S">
            <table:table-row><table:table-cell><text:p>a</text:p></table:table-cell></table:table-row>
            <table:table-row table:number-rows-repeated="5"/>
            <table:table-row><table:table-cell><text:p>b</text:p></table:table-cell></table:table-row>
            </table:table>"#;
        let (sheets, _) = ods_legacy(&make_xlsx(&[("content.xml", xml)])).unwrap();
        assert_eq!(sheets[0].rows[6][0], "b");
    }

    #[test]
    fn ods_repeats_are_capped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.ods");
        let content = r#"<office:document-content xmlns:office="o" xmlns:table="t" xmlns:text="x"><office:body><office:spreadsheet><table:table table:name="S1"><table:table-row><table:table-cell office:value-type="string"><text:p>a</text:p></table:table-cell><table:table-cell table:number-columns-repeated="2"><text:p>b</text:p></table:table-cell></table:table-row><table:table-row table:number-rows-repeated="1048576"><table:table-cell table:number-columns-repeated="16384"/></table:table-row></table:table></office:spreadsheet></office:body></office:document-content>"#;
        let bytes = {
            let mut cursor = Cursor::new(Vec::new());
            {
                let mut w = zip::ZipWriter::new(&mut cursor);
                w.start_file("content.xml", zip::write::SimpleFileOptions::default()).unwrap();
                w.write_all(content.as_bytes()).unwrap();
                w.finish().unwrap();
            }
            cursor.into_inner()
        };
        std::fs::write(&path, bytes).unwrap();
        let out = read(&path, "ods", true).unwrap();
        let s = &out.sheets[0];
        assert_eq!(s.name, "S1");
        assert_eq!(s.rows.len(), 1);
        let texts: Vec<&str> = s.rows[0].iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["a", "b", "b"]);
    }

    #[test]
    fn xls_reads_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.xls");
        let rows = vec![vec!["Name".to_string(), "42".to_string()]];
        let bytes = craft_xls::testing::workbook(&[("Sheet1", rows)]).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let out = read(&path, "xls", false).unwrap();
        assert_eq!(out.total_sheets, 1);
        let s = &out.sheets[0];
        assert_eq!(s.name, "Sheet1");
        assert_eq!(s.rows[0][0].text, "Name");
        assert_eq!(s.rows[0][1].text, "42");
    }

    #[test]
    fn corrupt_inputs_return_clean_errors() {
        let dir = tempfile::tempdir().unwrap();
        for (name, ext, data) in [
            ("garbage.xlsx", "xlsx", &b"not a zip"[..]),
            ("garbage.ods", "ods", &b"not a zip"[..]),
            ("garbage.xls", "xls", &b"not an xls"[..]),
            ("empty.xlsx", "xlsx", &b""[..]),
        ] {
            let p = dir.path().join(name);
            std::fs::write(&p, data).unwrap();
            let res = read(&p, ext, false);
            assert!(res.is_err(), "{name} should fail cleanly");
            let err = res.unwrap_err();
            assert_eq!(err.code, ErrorCode::Corrupt, "{name}");
            assert!(!err.message.is_empty(), "{name}");
        }
        assert_eq!(read(&dir.path().join("missing.xlsx"), "xlsx", false).unwrap_err().code, ErrorCode::Corrupt);
    }
}
