//! Windows Property System (`IPropertyStore`) reader & catalog for Details columns.
//!
//! Uses `SHGetPropertyStoreFromParsingName` with `GPS_BESTEFFORT | GPS_NO_OPLOCK`
//! (one open per file reads all chosen columns), formats values with
//! `PSFormatForDisplayAlloc`, and strictly skips online-only cloud placeholders
//! so reading columns never triggers cloud downloads.

use std::path::Path;
use std::time::Duration;

use folderfox_core::propcols::PropValue;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear, PropVariantToFileTime};
use windows::Win32::System::Variant::{
    PSTF_UTC, VT_FILETIME, VT_I4, VT_I8, VT_LPWSTR, VT_UI4, VT_UI8,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    GPS_BESTEFFORT, GPS_NO_OPLOCK, IPropertyDescription, IPropertyDescriptionList,
    IPropertyStore, PDFF_DEFAULT, PDEF_VIEWABLE, PSEnumeratePropertyDescriptions,
    PSFormatForDisplayAlloc, PSGetPropertyKeyFromName, SHGetPropertyStoreFromParsingName,
};
use windows::core::{Interface as _, PCWSTR, PWSTR};

use crate::wide::wide;

#[derive(Clone, Debug)]
pub struct SystemPropInfo {
    pub canonical: String,
    pub display_name: String,
}

/// Curated common Windows properties shown at the top of the column chooser.
pub const COMMON_PROPS: &[(&str, &str)] = &[
    ("System.Image.Dimensions", "Размеры (изображение)"),
    ("System.Photo.DateTaken", "Дата съёмки"),
    ("System.Photo.CameraModel", "Модель камеры"),
    ("System.Media.Duration", "Продолжительность"),
    ("System.Music.Artist", "Исполнитель"),
    ("System.Music.AlbumTitle", "Альбом"),
    ("System.Title", "Название"),
    ("System.Audio.EncodingBitrate", "Битрейт аудио"),
    ("System.Video.FrameWidth", "Ширина кадра"),
    ("System.Video.FrameHeight", "Высота кадра"),
    ("System.Video.FrameRate", "Частота кадров"),
    ("System.Author", "Авторы"),
    ("System.Document.PageCount", "Страниц"),
];

/// Enumerates all viewable properties registered in the Windows Property System.
pub fn list_viewable_properties() -> Vec<SystemPropInfo> {
    crate::sta::call(Duration::from_secs(5), Duration::from_secs(10), |_| unsafe {
        let mut raw = std::ptr::null_mut();
        if PSEnumeratePropertyDescriptions(
            PDEF_VIEWABLE,
            &IPropertyDescriptionList::IID,
            &mut raw,
        )
        .is_err()
            || raw.is_null()
        {
            return Vec::new();
        }
        let list = IPropertyDescriptionList::from_raw(raw);
        let count = list.GetCount().unwrap_or(0);
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(desc): windows::core::Result<IPropertyDescription> = list.GetAt(i) else {
                continue;
            };
            let canonical = desc.GetCanonicalName().ok().and_then(|p| take_pwstr(p)).unwrap_or_default();
            let display_name = desc.GetDisplayName().ok().and_then(|p| take_pwstr(p)).unwrap_or_default();
            if !canonical.is_empty() && !display_name.is_empty() {
                out.push(SystemPropInfo { canonical, display_name });
            }
        }
        out.sort_by_key(|a| a.display_name.to_lowercase());
        out
    })
    .unwrap_or_default()
}

/// Reads `canonicals` for `path` in one `IPropertyStore` open (on STA thread).
/// Never opens online-only cloud placeholders or directories.
pub fn read_file_properties(path: &Path, canonicals: &[String]) -> Vec<PropValue> {
    if canonicals.is_empty() || path.is_dir() || crate::syncroots::is_placeholder_path(path) {
        return vec![PropValue::Empty; canonicals.len()];
    }
    let path_buf = path.to_path_buf();
    let names = canonicals.to_vec();
    crate::sta::call(Duration::from_secs(8), Duration::from_secs(2), move |_| unsafe {
        let w = wide(&path_buf);
        let Ok(store): windows::core::Result<IPropertyStore> = SHGetPropertyStoreFromParsingName(
            PCWSTR(w.as_ptr()),
            None,
            GPS_BESTEFFORT | GPS_NO_OPLOCK,
        ) else {
            return vec![PropValue::Empty; names.len()];
        };
        let mut out = Vec::with_capacity(names.len());
        for cname in &names {
            let cw = wide(cname);
            let mut key = PROPERTYKEY::default();
            if PSGetPropertyKeyFromName(PCWSTR(cw.as_ptr()), &mut key).is_err() {
                out.push(PropValue::Empty);
                continue;
            }
            let Ok(pv) = store.GetValue(&key).map(Value) else {
                out.push(PropValue::Empty);
                continue;
            };
            let pv = &pv.0;
            let display = PSFormatForDisplayAlloc(&key, pv, PDFF_DEFAULT)
                .ok()
                .and_then(|p| take_pwstr(p))
                .unwrap_or_default();
            if display.is_empty() {
                out.push(PropValue::Empty);
                continue;
            }
            let vt = pv.vt();
            let val = if vt == VT_UI4 || vt == VT_UI8 {
                let raw = u64::try_from(pv).unwrap_or(0);
                PropValue::Unsigned { raw, display }
            } else if vt == VT_I4 || vt == VT_I8 {
                let raw = i64::try_from(pv).unwrap_or(0);
                PropValue::Number { raw, display }
            } else if vt == VT_FILETIME {
                date_property(pv, display)
            } else if vt == VT_LPWSTR || !display.is_empty() {
                PropValue::Text(display)
            } else {
                PropValue::Empty
            };
            out.push(val);
        }
        out
    })
    .unwrap_or_else(|_| vec![PropValue::Empty; canonicals.len()])
}

fn date_property(value: &PROPVARIANT, display: String) -> PropValue {
    let Ok(ft) = (unsafe { PropVariantToFileTime(value, PSTF_UTC) }) else {
        return PropValue::Text(display);
    };
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    // Divide before subtracting the 1601-to-1970 offset to floor dates before 1970.
    let unix_ms = (ticks / 10_000) as i64 - 11_644_473_600_000;
    PropValue::Date { unix_ms, display }
}

#[test]
fn filetime_properties_preserve_epoch_and_subsecond_order() {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Com::StructuredStorage::InitPropVariantFromFileTime;

    let read = |ticks: u64| {
        let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let value = unsafe { InitPropVariantFromFileTime(&ft) }.unwrap();
        assert_eq!(value.vt(), VT_FILETIME);
        date_property(&value, "same formatted date".into())
    };
    let epoch = 116_444_736_000_000_000;
    for (ticks, unix_ms) in [
        (epoch - 1, -1),
        (epoch, 0),
        (epoch + 12_345, 1),
        (133_444_736_001_230_000, 1_700_000_000_123),
    ] {
        assert_eq!(read(ticks), PropValue::Date { unix_ms, display: "same formatted date".into() });
    }
    let earlier = read(epoch);
    let later = read(epoch + 12_345);
    assert!(earlier.cmp_typed(&later, true).is_lt());
    assert!(earlier.cmp_typed(&later, false).is_gt());
}

/// A property value that frees what it holds.
struct Value(PROPVARIANT);

impl Drop for Value {
    fn drop(&mut self) {
        // SAFETY: the value came from the property store and is cleared once.
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }
}

unsafe fn take_pwstr(pw: PWSTR) -> Option<String> {
    if pw.is_null() {
        return None;
    }
    let s = unsafe { pw.to_string().ok() };
    unsafe { CoTaskMemFree(Some(pw.0 as *const _)) };
    s
}
