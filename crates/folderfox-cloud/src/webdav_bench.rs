//! Reading a `PROPFIND` answer of a folder with 10 000 entries.

use core::prelude::v1::test;

use std::fmt::Write as _;

use super::parse_multistatus;
use folderfox_core::bench::measure;

const COUNT: usize = 10_000;

#[test]
#[ignore = "benchmark"]
fn bench_webdav_parse() {
    let response = |out: &mut String, href: &str, kind: &str, size: usize| {
        writeln!(
            out,
            "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:resourcetype>{kind}</d:resourcetype>\
             <d:getcontentlength>{size}</d:getcontentlength>\
             <d:getlastmodified>Wed, 01 May 2024 12:34:56 GMT</d:getlastmodified></d:prop>\
             <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
        )
        .unwrap();
    };
    // `prefix` is what the server puts before the hrefs.
    let answer = |prefix: &str| {
        let mut xml = String::from("<?xml version=\"1.0\"?>\n<d:multistatus xmlns:d=\"DAV:\">\n");
        response(&mut xml, &format!("{prefix}/dav/folder/"), "<d:collection/>", 0);
        for i in 0..COUNT {
            response(&mut xml, &format!("{prefix}/dav/folder/report%20{i:05}%20&amp;%20notes.txt"), "", i);
        }
        xml.push_str("</d:multistatus>");
        xml
    };
    // The second one as behind a proxy that rewrites hrefs.
    for (name, prefix) in [("webdav_parse_10k", ""), ("webdav_parse_10k_rewritten_href", "/proxy")] {
        let xml = answer(prefix);
        let parse = || parse_multistatus(&xml, "folder", "dav/folder").unwrap();
        assert_eq!(parse().len(), COUNT);
        measure(name, 10, Some(xml.len() as u64), parse);
    }
}
