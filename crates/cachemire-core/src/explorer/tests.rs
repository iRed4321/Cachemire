use super::*;
use crate::redis_value_type::RedisValueType;
use crate::session::ScriptKey;
use serde_json::Value;

fn bytes(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

#[test]
fn the_search_scripts_answer_becomes_the_keys_entries_and_marks_the_streams_to_read() {
    let reply: Vec<ScriptKey> = vec![
        (bytes("h"), bytes("hash"), 0, vec![bytes("a"), bytes("needle"), bytes("b"), bytes("Needle 2")]),
        (bytes("s"), bytes("stream"), 1, Vec::new()),
        (bytes("only-the-name"), bytes("string"), 0, Vec::new()),
        (bytes("z"), bytes("zset"), 0, vec![bytes("1.5"), bytes("member")]),
    ];
    let (keys, to_read) = keys_of_script_reply(reply);
    assert_eq!(keys.iter().map(|k| k.key.id()).collect::<Vec<_>>(), ["h", "s", "only-the-name", "z"]);
    assert_eq!(keys[0].entries, vec![("a".to_string(), "needle".to_string()), ("b".to_string(), "Needle 2".to_string())]);
    assert!(keys[0].key_type == RedisValueType::Hash && keys[1].key_type == RedisValueType::Stream);
    assert_eq!(to_read, vec![1], "the stream is read the ordinary way, at its place");
    assert!(keys[2].entries.is_empty(), "a key that only matches by name has no entries");
    assert_eq!(keys[3].entries, vec![("1.5".to_string(), "member".to_string())]);
}

#[test]
fn a_folder_named_like_a_glob_only_matches_itself() {
    assert_eq!(glob_escape(b"user:*"), b"user:\\*");
    assert_eq!(glob_escape(b"a?[b]\\c"), b"a\\?\\[b\\]\\\\c");
    assert_eq!(glob_escape(b"plain:"), b"plain:", "an ordinary prefix stays as it is");
}

#[test]
fn hash_fields_are_shown_in_natural_order_either_way() {
    let mut fields = vec!["a10", "b", "a2", "10", "2"];
    sort_by_field_name(&mut fields, |f| f, false);
    assert_eq!(fields, ["2", "10", "a2", "a10", "b"]);
    sort_by_field_name(&mut fields, |f| f, true);
    assert_eq!(fields, ["b", "a10", "a2", "10", "2"]);
}

#[test]
fn a_score_json_cant_hold_becomes_null() {
    assert_eq!(score_to_json(1.5), serde_json::json!(1.5));
    assert_eq!(score_to_json(f64::INFINITY), Value::Null, "ZADD accepts +inf");
    assert_eq!(score_to_json(f64::NAN), Value::Null);
}
