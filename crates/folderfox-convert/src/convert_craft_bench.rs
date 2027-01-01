//! The conversions that need no ffmpeg, on generated input.

use core::prelude::v1::test;

use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::convert_craft::{convert, convert_photo};
use folderfox_core::bench::{Dir, Rng, measure_with};
use crate::convert::Photo;

/// A gradient with a little noise: neither flat nor incompressible.
fn picture(path: &Path, width: u32, height: u32) {
    let mut rng = Rng::new(9);
    image::RgbImage::from_fn(width, height, |x, y| {
        let noise = (rng.next() % 8) as u32;
        image::Rgb([((x / 16 + noise) % 256) as u8, ((y / 12 + noise) % 256) as u8, (((x + y) / 28 + noise) % 256) as u8])
    })
    .save(path)
    .unwrap();
}

fn case(name: &str, n: usize, src: &Path, dst: &Path) {
    let bytes = std::fs::metadata(src).unwrap().len();
    let no = AtomicBool::new(false);
    measure_with(
        name,
        n,
        Some(bytes),
        || {
            let _ = std::fs::remove_file(dst);
        },
        |()| convert(src, dst, &no).unwrap(),
    );
}

#[test]
#[ignore = "benchmark"]
fn bench_convert_images() {
    crate::init_hooks();
    let dir = Dir::new("convimg");
    let large = dir.path().join("large.png");
    picture(&large, 4000, 3000);
    for ext in ["jpg", "webp", "bmp", "tiff", "ico", "pdf"] {
        case(&format!("convert_png12mp_{ext}"), 5, &large, &dir.path().join(format!("out.{ext}")));
    }
    let jpg = dir.path().join("large.jpg");
    picture(&jpg, 4000, 3000);
    case("convert_jpg12mp_png", 5, &jpg, &dir.path().join("out.png"));
    // The slow encoders get a smaller picture.
    let small = dir.path().join("small.png");
    picture(&small, 1600, 1200);
    for ext in ["avif", "jxl"] {
        case(&format!("convert_png2mp_{ext}"), 3, &small, &dir.path().join(format!("out.{ext}")));
    }
    let resized = dir.path().join("resized.jpg");
    let options = Photo { format: "jpg".into(), quality: 85, side: 1920, ..Default::default() };
    let no = AtomicBool::new(false);
    measure_with(
        "convert_photo_jpg12mp_resize_1920",
        5,
        None,
        || {
            let _ = std::fs::remove_file(&resized);
        },
        |()| convert_photo(&jpg, &resized, &options, None, &no).unwrap(),
    );
}

#[test]
#[ignore = "benchmark"]
fn bench_convert_documents() {
    crate::init_hooks();
    let dir = Dir::new("convdoc");
    let mut rng = Rng::new(13);

    let md = dir.path().join("doc.md");
    let text: String = (0..2_000)
        .map(|i| format!("## Part {i}\n\n{}\n\n- one\n- **two**\n\n", String::from_utf8(rng.text(400)).unwrap()))
        .collect();
    std::fs::write(&md, text).unwrap();
    case("convert_md_docx_2k_parts", 5, &md, &dir.path().join("out.docx"));
    let docx = dir.path().join("doc.docx");
    convert(&md, &docx, &AtomicBool::new(false)).unwrap();
    for ext in ["html", "odt", "md"] {
        case(&format!("convert_docx_{ext}_2k_parts"), 5, &docx, &dir.path().join(format!("from_docx.{ext}")));
    }

    let csv = dir.path().join("table.csv");
    let mut table = String::from("id,name,size,price,note,a,b,c,d,e\n");
    for i in 0..20_000 {
        let r = rng.next() % 100_000;
        table.push_str(&format!("{i},item {r},{r},{}.{:02},\"note, {r}\",1,2,3,4,5\n", r / 100, r % 100));
    }
    std::fs::write(&csv, table).unwrap();
    case("convert_csv_xlsx_20k_rows", 5, &csv, &dir.path().join("out.xlsx"));
    let xlsx = dir.path().join("table.xlsx");
    convert(&csv, &xlsx, &AtomicBool::new(false)).unwrap();
    for ext in ["csv", "json", "ods"] {
        case(&format!("convert_xlsx_{ext}_20k_rows"), 5, &xlsx, &dir.path().join(format!("from_xlsx.{ext}")));
    }
}
