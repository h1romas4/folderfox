//! Reading a `ListObjectsV2` answer with 10 000 keys (a server sends at most
//! 1000 at a time, so this is ten pages' worth).

use core::prelude::v1::test;

use std::fmt::Write as _;

use super::parse_page;
use folderfox_core::bench::measure;

const COUNT: usize = 10_000;

#[test]
#[ignore = "benchmark"]
fn bench_s3_parse() {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
         <Name>bucket</Name><Prefix>folder/</Prefix><EncodingType>url</EncodingType>",
    );
    for i in 0..COUNT {
        write!(
            xml,
            "<Contents><Key>folder/report+{i:05}+%26+notes.txt</Key><LastModified>2024-05-01T12:34:56.000Z</LastModified>\
             <ETag>&quot;d41d8cd98f00b204e9800998ecf8427e&quot;</ETag><Size>{i}</Size>\
             <StorageClass>STANDARD</StorageClass></Contents>"
        )
        .unwrap();
    }
    xml.push_str("<NextContinuationToken>abc</NextContinuationToken></ListBucketResult>");
    let parse = || parse_page(&xml, true).unwrap();
    assert_eq!(parse().objects.len(), COUNT);
    measure("s3_parse_page_10k", 10, Some(xml.len() as u64), parse);
}
