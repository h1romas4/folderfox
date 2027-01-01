//! Spreadsheet input shared between the standalone worker and host.
use craft_xlsx::{CellValue, Error, Package, StringItem, Styles};

pub fn strings(package: &mut Package<'_>) -> Result<Vec<StringItem>, Error> {
    let before = package.warnings().len();
    let strings = package.shared_strings()?;
    // The pinned reader salvages partial XML. Never silently export the
    // salvaged prefix as if it were the complete shared-string table.
    for warning in &package.warnings()[before..] {
        if warning.starts_with("shared strings are damaged") || warning.starts_with("missing part ") {
            return Err(Error::Invalid(warning.clone()));
        }
    }
    Ok(strings)
}

pub fn styles(package: &mut Package<'_>) -> Result<Option<Styles>, Error> {
    let before = package.warnings().len();
    let styles = package.styles()?;
    if let Some(warning) = package.warnings()[before..].iter().find(|s| s.as_str() != "no styles part") {
        return Err(Error::Invalid(warning.clone()));
    }
    Ok(styles)
}

pub fn check_string(value: &CellValue, strings: &[StringItem]) -> Result<(), Error> {
    if let CellValue::Shared(index) = value
        && *index as usize >= strings.len()
    {
        return Err(Error::Invalid(format!("missing shared string {index}")));
    }
    Ok(())
}

/// Keep interior blank rows at their real coordinates. Tail padding is
/// trimmed later, so empty rows need no cloned cell storage.
pub fn repeat_row(rows: &mut Vec<Vec<String>>, row: &mut Vec<String>, repeat: usize, max: usize) -> bool {
    let n = repeat.min(max.saturating_sub(rows.len()));
    if row.iter().all(String::is_empty) {
        rows.resize_with(rows.len() + n, Vec::new);
    } else {
        rows.extend(std::iter::repeat_n(std::mem::take(row), n));
    }
    row.clear();
    n < repeat
}

/// Pad only the visible grid, retaining gaps between populated rows.
pub fn normalize_rows(mut rows: Vec<Vec<String>>, max_rows: usize, max_cols: usize) -> Vec<Vec<String>> {
    rows.truncate(max_rows);
    while rows.last().is_some_and(|r| r.iter().all(String::is_empty)) {
        rows.pop();
    }
    let width = rows.iter().map(Vec::len).max().unwrap_or(0).min(max_cols);
    for row in &mut rows {
        row.resize(width, String::new());
    }
    rows
}
