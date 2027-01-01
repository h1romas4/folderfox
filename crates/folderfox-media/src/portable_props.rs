//! Portable metadata reader (image dimensions, audio tags/duration/bitrate via `lofty`,
//! PDF page count via `hayro`) for Details Property Columns on Linux.

#![cfg_attr(windows, allow(dead_code))]

use std::path::Path;

use folderfox_core::propcols::PropValue;

/// Curated property columns available everywhere (matches Windows canonical keys).
#[cfg_attr(windows, allow(dead_code))]
pub const PORTABLE_PROPS: &[(&str, &str)] = &[
    ("System.Image.Dimensions", "Размеры (изображение)"),
    ("System.Media.Duration", "Продолжительность"),
    ("System.Music.Artist", "Исполнитель"),
    ("System.Music.AlbumTitle", "Альбом"),
    ("System.Title", "Название"),
    ("System.Audio.EncodingBitrate", "Битрейт аудио"),
    ("System.Document.PageCount", "Страниц"),
];

/// Reads portable file properties (image dimensions, audio tags/duration/bitrate, PDF pages)
/// without Windows `IPropertyStore`. Safe to call on background threads on any OS.
#[cfg_attr(windows, allow(dead_code))]
pub fn read_portable_properties(path: &Path, canonicals: &[String]) -> Vec<PropValue> {
    if canonicals.is_empty() || path.is_dir() {
        return vec![PropValue::Empty; canonicals.len()];
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let is_image = matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "ico" | "qoi" | "tga" | "jxl" | "avif" | "heic" | "heif"
    );
    let is_audio = matches!(
        ext.as_str(),
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "aiff" | "wma"
    );
    let is_pdf = ext == "pdf";

    let img_dims = if is_image && canonicals.iter().any(|c| c == "System.Image.Dimensions") {
        read_image_dimensions(path)
    } else {
        None
    };

    let audio_info = if is_audio
        && canonicals.iter().any(|c| {
            matches!(
                c.as_str(),
                "System.Media.Duration"
                    | "System.Music.Artist"
                    | "System.Music.AlbumTitle"
                    | "System.Title"
                    | "System.Audio.EncodingBitrate"
            )
        }) {
        read_audio_props(path)
    } else {
        None
    };

    let pdf_pages = if is_pdf && canonicals.iter().any(|c| c == "System.Document.PageCount") {
        crate::viewers::pdf::info_light(path).ok().map(|pages| pages as u64)
    } else {
        None
    };

    canonicals
        .iter()
        .map(|c| match c.as_str() {
            "System.Image.Dimensions" => match img_dims {
                Some((w, h)) => PropValue::Text(format!("{w} × {h}")),
                None => PropValue::Empty,
            },
            "System.Media.Duration" => match audio_info.as_ref().filter(|a| a.duration_ms > 0) {
                Some(a) => {
                    let secs = a.duration_ms / 1000;
                    let mins = secs / 60;
                    let rem = secs % 60;
                    PropValue::Unsigned {
                        raw: a.duration_ms,
                        display: format!("{mins}:{rem:02}"),
                    }
                }
                None => PropValue::Empty,
            },
            "System.Music.Artist" => audio_info
                .as_ref()
                .and_then(|a| a.artist.clone())
                .map(PropValue::Text)
                .unwrap_or(PropValue::Empty),
            "System.Music.AlbumTitle" => audio_info
                .as_ref()
                .and_then(|a| a.album.clone())
                .map(PropValue::Text)
                .unwrap_or(PropValue::Empty),
            "System.Title" => audio_info
                .as_ref()
                .and_then(|a| a.title.clone())
                .map(PropValue::Text)
                .unwrap_or(PropValue::Empty),
            "System.Audio.EncodingBitrate" => match audio_info.as_ref().and_then(|a| a.bitrate_kbps) {
                Some(kbps) => PropValue::Unsigned {
                    raw: kbps as u64,
                    display: crate::i18n::trf("{} кбит/с", &[&kbps]),
                },
                None => PropValue::Empty,
            },
            "System.Document.PageCount" => match pdf_pages {
                Some(n) => PropValue::Unsigned {
                    raw: n,
                    display: n.to_string(),
                },
                None => PropValue::Empty,
            },
            _ => PropValue::Empty,
        })
        .collect()
}

struct AudioMeta {
    duration_ms: u64,
    bitrate_kbps: Option<u32>,
    artist: Option<String>,
    album: Option<String>,
    title: Option<String>,
}

fn read_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    if crate::preview_decode::is_modern_photo_ext(path) || crate::photo_codecs::is_modern_photo_file(path) {
        match crate::preview_client::decode_photo_thumb(path, 64) {
            Ok((_, _, _, info)) => {
                return info.iter().find_map(|(_, value)| {
                    let (w, h) = value.split_once('×')?;
                    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
                });
            }
            Err(crate::preview_client::WorkerError::Unavailable) => {}
            Err(_) => return None,
        }
    }
    image::image_dimensions(path).ok()
}

fn read_audio_props(path: &Path) -> Option<AudioMeta> {
    match crate::preview_client::inspect_audio(path, 0) {
        Ok((meta, _cover)) => Some(AudioMeta {
            duration_ms: meta.duration_secs.unwrap_or(0).saturating_mul(1000),
            bitrate_kbps: meta.bitrate_kbps,
            artist: meta.artist,
            album: meta.album,
            title: meta.title,
        }),
        Err(crate::preview_client::WorkerError::Unavailable) => read_audio_props_in_process(path),
        Err(_) => None,
    }
}

fn read_audio_props_in_process(path: &Path) -> Option<AudioMeta> {
    use lofty::file::{AudioFile as _, TaggedFileExt as _};
    use lofty::tag::Accessor as _;
    const MAX_AUDIO_BYTES: u64 = 512 << 20;
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_AUDIO_BYTES {
        return None;
    }
    let tagged = lofty::read_from_path(path).ok()?;
    let props = tagged.properties();
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
    Some(AudioMeta {
        duration_ms: props.duration().as_millis() as u64,
        bitrate_kbps: props.audio_bitrate(),
        artist: tag.and_then(|t| t.artist().map(|s| s.into_owned())),
        album: tag.and_then(|t| t.album().map(|s| s.into_owned())),
        title: tag.and_then(|t| t.title().map(|s| s.into_owned())),
    })
}
