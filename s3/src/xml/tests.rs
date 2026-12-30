use super::*;

#[test]
fn a_list_answer_parses_objects_prefixes_and_the_token_in_any_order() {
    let body = br#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>b</Name><Prefix>p/</Prefix><KeyCount>3</KeyCount><MaxKeys>3</MaxKeys>
  <IsTruncated>true</IsTruncated>
  <Contents><Key>p/a &amp; b.txt</Key><LastModified>2026-12-30T10:00:00.000Z</LastModified><ETag>"x"</ETag><Size>5</Size></Contents>
  <CommonPrefixes><Prefix>p/d/</Prefix></CommonPrefixes>
  <Contents><Key>p/z</Key><LastModified>2026-12-30T10:00:01Z</LastModified><Size>0</Size></Contents>
  <NextContinuationToken>tok</NextContinuationToken>
</ListBucketResult>"#;
    let list: ListBucketResult = from_slice(body).expect("parse");
    assert!(list.is_truncated);
    assert_eq!(list.next_continuation_token.as_deref(), Some("tok"));
    let keys: Vec<_> = list.contents.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(keys, ["p/a & b.txt", "p/z"]);
    assert_eq!(list.contents[0].size, 5);
    assert_eq!(list.common_prefixes[0].prefix, "p/d/");
    let empty: ListBucketResult =
        from_slice(b"<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>")
            .expect("empty");
    assert!(empty.contents.is_empty() && empty.next_continuation_token.is_none());
}

#[test]
fn requests_serialize_as_s3_expects() {
    let xml = to_string(&CompleteMultipartUpload::new(vec![
        Part {
            number: 1,
            etag: "\"a\"".into(),
        },
        Part {
            number: 2,
            etag: "\"b\"".into(),
        },
    ]))
    .expect("xml");
    assert!(
        xml.starts_with(
            "<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">"
        ),
        "{xml}"
    );
    assert!(xml.contains("<Part><PartNumber>1</PartNumber><ETag>\"a\"</ETag></Part><Part><PartNumber>2</PartNumber>"), "{xml}");
    let delete = Delete::quiet(["a<b", "c/", "t\tn\nr\r 'q\"&>"]);
    let xml = delete.to_xml();
    assert!(
        xml.starts_with("<Delete xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">"),
        "{xml}"
    );
    assert!(
        xml.contains(
            "<Quiet>true</Quiet><Object><Key>a&lt;b</Key></Object><Object><Key>c/</Key></Object>"
        ),
        "{xml}"
    );
    assert!(
        xml.contains("<Key>t&#9;n&#10;r&#13; &apos;q&quot;&amp;&gt;</Key>"),
        "{xml}"
    );
    let back: Delete = from_slice(xml.as_bytes()).expect("round trip");
    assert_eq!(back, delete, "every key comes back exactly");
}

#[test]
fn only_characters_xml_can_carry_are_xml_safe() {
    assert!(xml_safe("a b\tc\nd\re é 😀"));
    for bad in ["\0", "a\u{1}b", "\u{b}", "\u{1f}", "\u{FFFE}", "\u{FFFF}"] {
        assert!(!xml_safe(bad), "{bad:?}");
    }
}

#[test]
fn error_bodies_and_their_root_are_recognized() {
    let body = b"<?xml version=\"1.0\"?>\n<Error><Code>NoSuchKey</Code><Message>gone</Message><Key>k</Key></Error>";
    assert_eq!(root_name(body), Some("Error"));
    let err: ErrorBody = from_slice(body).expect("parse");
    assert_eq!(
        (err.code.as_str(), err.message.as_str()),
        ("NoSuchKey", "gone")
    );
    assert_eq!(
        root_name(b"  <CopyObjectResult><ETag>x</ETag></CopyObjectResult>"),
        Some("CopyObjectResult")
    );
    assert_eq!(
        root_name(b"<!-- c --><DeleteResult/>"),
        Some("DeleteResult")
    );
    assert_eq!(root_name(b""), None);
    let deleted: DeleteResult = from_slice(
        b"<DeleteResult><Deleted><Key>a</Key></Deleted><Error><Key>b</Key><Code>AccessDenied</Code><Message>no</Message></Error></DeleteResult>",
    )
    .expect("parse");
    assert_eq!(deleted.errors.len(), 1);
    assert_eq!(deleted.errors[0].code, "AccessDenied");
    let refused = deleted.into_result().expect_err("refused key");
    assert_eq!(
        (refused.status(), refused.code()),
        (Some(200), "AccessDenied")
    );
    assert!(!refused.is_retryable(), "{refused}");
    let absent = DeleteResult {
        errors: vec![DeleteError {
            key: "gone".into(),
            code: "NoSuchKey".into(),
            message: String::new(),
        }],
    };
    assert_eq!(absent.into_result(), Ok(()));
    let up: InitiateMultipartUploadResult = from_slice(
        b"<InitiateMultipartUploadResult><Bucket>b</Bucket><Key>k</Key><UploadId>u-1</UploadId></InitiateMultipartUploadResult>",
    )
    .expect("parse");
    assert_eq!(up.upload_id, "u-1");
}
