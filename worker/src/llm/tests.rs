use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

/// A one-shot HTTP server on localhost: answers the first request with
/// `status` and `body` after `delay`, and hands back the request (head and
/// body) it got.
pub(crate) fn serve(
    status: u16,
    body: String,
    delay: Duration,
) -> (String, mpsc::Receiver<(String, Value)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/", listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut head = String::new();
        let mut len = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = v.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
            head.push_str(&line);
        }
        let mut raw = vec![0; len];
        reader.read_exact(&mut raw).unwrap();
        let _ = tx.send((head, serde_json::from_slice(&raw).unwrap_or(Value::Null)));
        std::thread::sleep(delay);
        let mut stream = stream;
        let _ = write!(
            stream,
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
    });
    (url, rx)
}

pub(crate) fn answer(content: &str) -> String {
    json!({"choices": [{"message": {"role": "assistant", "content": content}}]}).to_string()
}

pub(crate) fn llm(url: String, timeout: Duration) -> Llm {
    Llm::new(&LlmSettings {
        url,
        model: Some("qwen-vl".into()),
        api_key: Some(SecretString::from("sk-very-secret")),
        timeout,
    })
}

#[test]
fn keywords_come_from_the_chat_completion() {
    let (url, rx) = serve(
        200,
        answer("```json\n[\"Beach\", \"sunset\", \"beach\"]\n```"),
        Duration::ZERO,
    );
    let got = llm(url, Duration::from_secs(5))
        .keywords(b"jpegbytes")
        .unwrap();
    assert_eq!(got, ["beach", "sunset"]);
    let (head, body) = rx.recv().unwrap();
    assert!(head.starts_with("POST /v1/chat/completions "), "{head}");
    assert!(head.contains("Bearer sk-very-secret"), "{head}");
    assert_eq!(body["model"], "qwen-vl");
    assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
    assert_eq!(body["stream"], false);
    assert!(body["temperature"].as_f64().unwrap() <= 0.5);
    assert!(body["max_tokens"].as_u64().is_some());
    let parts = &body["messages"][0]["content"];
    assert_eq!(parts[0]["type"], "text");
    let image = parts[1]["image_url"]["url"].as_str().unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(b"jpegbytes");
    assert_eq!(image, format!("data:image/jpeg;base64,{b64}"));
}

#[test]
fn http_errors_timeouts_and_unusable_answers_are_errors() {
    let (url, _rx) = serve(500, "{}".into(), Duration::ZERO);
    assert!(llm(url, Duration::from_secs(5)).keywords(b"x").is_err());
    let (url, _rx) = serve(200, answer("[\"late\"]"), Duration::from_secs(3));
    let err = llm(url, Duration::from_secs(1)).keywords(b"x").unwrap_err();
    assert!(!err.contains("sk-very-secret"), "{err}");
    let (url, _rx) = serve(200, answer("I cannot see an image."), Duration::ZERO);
    assert!(llm(url, Duration::from_secs(5)).keywords(b"x").is_err());
    let (url, _rx) = serve(200, "not json".into(), Duration::ZERO);
    assert!(llm(url, Duration::from_secs(5)).keywords(b"x").is_err());
}

#[test]
fn an_empty_answer_is_no_keywords_not_an_error() {
    let (url, _rx) = serve(200, answer("[]"), Duration::ZERO);
    assert_eq!(llm(url, Duration::from_secs(5)).keywords(b"x"), Ok(vec![]));
}

#[test]
fn the_prompt_asks_for_precision_over_recall() {
    assert!(PROMPT.contains("return [] when unsure"));
    assert!(PROMPT.contains("Do not guess"));
    assert!(PROMPT.contains("at most 20"));
}

#[test]
fn without_a_model_the_field_is_omitted() {
    let settings = LlmSettings {
        url: "http://h/v1".into(),
        model: None,
        api_key: None,
        timeout: Duration::from_secs(1),
    };
    let client = Llm::new(&settings);
    assert_eq!(client.endpoint, "http://h/v1/chat/completions");
    assert!(client.body(b"x").get("model").is_none());
}

#[test]
fn keyword_lists_are_found_amid_prose_and_fences() {
    assert_eq!(parse_keywords(r#"["cat","dog"]"#).unwrap(), ["cat", "dog"]);
    assert_eq!(
        parse_keywords("Sure! [see below]\n```json\n[\"Cat\", 3, \"dog\"]\n```\nDone.").unwrap(),
        ["cat", "dog"]
    );
    assert_eq!(
        parse_keywords(r#"{"keywords": ["tree"]} trailing"#).unwrap(),
        ["tree"]
    );
    // An empty array is a valid "nothing sure": no keywords, not a failure.
    assert_eq!(parse_keywords("[]"), Some(vec![]));
    assert_eq!(parse_keywords("Not sure.\n```json\n[ ]\n```"), Some(vec![]));
    // The first JSON array wins: an empty one in prose means no keywords even
    // if a list follows — accepted, no keyword beats a doubtful one.
    assert_eq!(
        parse_keywords(r#"Nothing certain: []. Maybe ["cat"]?"#),
        Some(vec![])
    );
    for none in ["", "no list", "[1, 2]", "[\"\"]", "[\"unterminated"] {
        assert_eq!(parse_keywords(none), None, "{none}");
    }
}

#[test]
fn debug_never_shows_the_key() {
    let settings = LlmSettings {
        url: "http://h/v1".into(),
        model: None,
        api_key: Some(SecretString::from("sk-very-secret")),
        timeout: Duration::from_secs(1),
    };
    let shown = format!("{settings:?}");
    assert!(
        !shown.contains("sk-very-secret") && shown.contains("REDACTED"),
        "{shown}"
    );
}
