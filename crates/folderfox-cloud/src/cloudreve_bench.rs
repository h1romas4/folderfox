//! Reading a Cloudreve JSON listing of 10 000 files.

use core::prelude::v1::test;

use serde_json::{Value, json};

use super::{parse_envelope, parse_list};
use folderfox_core::bench::{measure, measure_with};

const COUNT: usize = 10_000;

#[test]
#[ignore = "benchmark"]
fn bench_cloudreve_parse() {
    let files: Vec<Value> = (0..COUNT)
        .map(|i| {
            json!({
                "type": i64::from(i % 50 == 0),
                "id": format!("id{i:08}"),
                "name": format!("report {i:05}.txt"),
                "size": i,
                "created_at": "2024-05-01T12:34:56+02:00",
                "updated_at": "2024-05-01T12:34:56+02:00",
                "path": format!("cloudreve://my/folder/report%20{i:05}.txt"),
                "owned": true,
            })
        })
        .collect();
    let text = json!({
        "code": 0,
        "msg": "",
        "data": { "files": files, "pagination": { "page": 0, "page_size": COUNT }, "storage_policy": { "id": "pol" } },
    })
    .to_string();
    let bytes = Some(text.len() as u64);
    let value = || serde_json::from_str::<Value>(&text).unwrap();
    let data = parse_envelope(value()).unwrap();
    assert_eq!(parse_list(data.clone(), "folder").unwrap().0.len(), COUNT);

    // The steps of one answer, then all of them.
    measure("cloudreve_json_10k", 10, bytes, value);
    measure_with("cloudreve_envelope_10k", 10, bytes, value, |v| parse_envelope(v).unwrap());
    measure_with("cloudreve_list_10k", 10, bytes, || data.clone(), |d| parse_list(d, "folder").unwrap().0.len());
    measure("cloudreve_parse_all_10k", 10, bytes, || parse_list(parse_envelope(value()).unwrap(), "folder").unwrap().0.len());
}
