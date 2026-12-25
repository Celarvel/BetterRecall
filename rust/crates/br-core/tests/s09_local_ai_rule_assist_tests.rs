// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Local AI probe parsing and AI Rule Assist placeholders (0.7.0 s9, s14).

use br_core::ai::local_ai::{base_of, leaves_pc, parse_ollama_tags, parse_openai_models};
use br_core::ai::BasicTextRedactor;
use br_core::ai::rule_assist::{redact_for_send, redact_rule, restore, strip_fences, user_message};

#[test]
fn openai_and_ollama_model_lists_parse_with_vision_and_cloud_flags() {
    let _why = br_testwhy::why!("s09 verified 2026-12-21: /v1/models and /api/tags lists parse; vision from capabilities/type/name, -cloud models flagged as leaving the PC");
    let m = parse_openai_models(r#"{"data":[{"id":"qwen3:8b","owned_by":"library"},{"id":"llava:7b"},{"id":"gpt-oss:120b-cloud"},{"id":"x","type":"vlm"}]}"#).unwrap();
    assert_eq!(m.len(), 4);
    assert!(!m[0].vision && !m[0].leaves_pc);
    assert!(m[1].vision);
    assert!(m[2].leaves_pc);
    assert!(m[3].vision);
    let t = parse_ollama_tags(r#"{"models":[{"name":"gemma3:4b","details":{"families":["gemma3"]}},{"name":"mistral:7b","details":{"families":["llama","clip"]}}]}"#).unwrap();
    assert!(t[0].vision && t[1].vision);
    assert!(parse_openai_models("not json").is_none());
    assert!(leaves_pc("openrouter/auto", ""));
    assert_eq!(base_of("http://127.0.0.1:11434/v1/"), "http://127.0.0.1:11434");
}

#[test]
fn rule_secrets_become_placeholders_and_come_back() {
    let _why = br_testwhy::why!("s09 verified 2026-12-21: header values, URL userinfo/query, token-shaped strings, match patterns and the user folder are hidden; restore puts values back and flags dropped/invented placeholders");
    let rule = "[[rule.step]]\nkind = \"http\"\nurl = \"http://me:pw@127.0.0.1:8123/api?token=abc&x=\"\nheaders = { \"Authorization\" = \"Bearer zz\" }\nkey = \"sk1234567890abcdefghij\"\npath = \"C:\\\\Users\\\\Alice\\\\Documents\\\\a.txt\"\n[rule.trigger]\ntext_contains = \"MyBank\"\nname = \"plain\"\n";
    let r = redact_rule(rule, Some(r"C:\Users\Alice"), None);
    for secret in ["me:pw", "abc", "Bearer zz", "sk1234567890abcdefghij", "Alice", "MyBank"] {
        assert!(!r.text.contains(secret), "{secret} leaked: {}", r.text);
    }
    assert!(r.text.contains("\"Authorization\""));
    assert!(r.text.contains("name = \"plain\""));
    assert!(r.text.contains("%USERPROFILE%"));
    assert_eq!(r.count, 5);
    let back = restore(&r.text, &r.secrets);
    assert!(back.dropped.is_empty() && back.invented.is_empty());
    assert!(back.text.contains("Bearer zz") && back.text.contains("MyBank") && back.text.contains("me:pw@"));
    let bad = restore("a = \"<secret-1>\"\nb = \"<secret-9>\"", &r.secrets);
    assert_eq!(bad.invented, vec![9]);
    assert_eq!(bad.dropped, vec![2, 3, 4, 5]);
    assert!(bad.text.contains("b = \"\""));
    assert_eq!(strip_fences("```toml\na = 1\n```"), "a = 1");
}

#[test]
fn inline_table_and_multiline_values_are_hidden() {
    let _why = br_testwhy::why!("s09 verified 2026-12-21: review fix, inline-table pattern keys (capture = { title_contains }), nested http headers and multi-line array/triple-quoted pattern values become placeholders; keys and plain values stay");
    let rule = "[gate.rules.bank]\ncapture = { app = \"bank.exe\", title_contains = \"MyBank\", text_contains = \"password\" }\nhttp = { url = \"http://127.0.0.1:9/x\", headers = { Authorization = \"Bearer abcdef\" } }\ntext_contains = [\n  \"OtherBank\",\n  \"pin code\"\n]\ntitle_matches = \"\"\"\nSecret Title\n\"\"\"\nlabel = \"keep me\"\n";
    let r = redact_rule(rule, None, None);
    for secret in ["MyBank", "password", "Bearer abcdef", "OtherBank", "pin code", "Secret Title"] {
        assert!(!r.text.contains(secret), "{secret} leaked: {}", r.text);
    }
    for kept in ["app = \"bank.exe\"", "Authorization = ", "label = \"keep me\"", "http://127.0.0.1:9/x", "[gate.rules.bank]"] {
        assert!(r.text.contains(kept), "{kept} missing: {}", r.text);
    }
    let back = restore(&r.text, &r.secrets);
    assert_eq!(back.text, rule);
}

#[test]
fn rule_assist_gives_back_every_value_it_hid() {
    let _why = br_testwhy::why!("s20 F3: the text check for AI Rule Assist replaced URL paths, token and secret values, e-mails and long numbers by [redacted] for good, ate the closing quote and broke the rule; everything it finds becomes a numbered placeholder that restore puts back");
    let rule = "# ask alice@example.com, password: blau rot\r\n[[rule]] # id 20261221103000\r\nname = \"Door 20261221103000\"\r\nenabled = true\r\nid = 20261221103000\r\nretry = 3\r\n[rule.trigger]\r\nwebhook = { name = \"a\", secret = \"phone\" }\r\n[[rule.step]]\r\nhttp = { url = \"http://127.0.0.1:8123/api/webhook/front-door\", headers = { Authorization = \"Bearer zz\" } }\r\n[[rule.step]]\r\nhttp = { url = 'http://me:pw@192.168.1.20:8080/x?a=1&b=two', token = 'x y', body = \"mail bob@example.com \\\"now\\\" \\\\ 0912345678\" }\r\n[[rule.step]]\r\nprogram = { path = 'C:\\Tools\\a.exe', args = [\"--key\", \"AKIAIOSFODNN7EXAMPLE\", \"\"\"two\r\npassword: \"q\" w\r\n\"\"\"] }\r\n";
    for placeholders in [true, false] {
        let r = redact_for_send("Mail carol@example.com", rule, "use dave@example.com and http://10.0.0.5/secret", placeholders, &BasicTextRedactor);
        let sent = user_message(&r);
        for hidden in ["alice@", "blau", "20261221103000", "\"phone\"", "front-door", "192.168.1.20", "me:pw", "x y", "bob@", "0912345678", "AKIAIOSFODNN7EXAMPLE", "\"q\" w", "carol@", "dave@", "10.0.0.5/s"] {
            assert!(!sent.contains(hidden), "{hidden} leaked: {sent}");
        }
        assert!(!sent.contains("[redacted]"), "{sent}");
        for kept in ["http://127.0.0.1:8123/<secret-", "retry = 3", "enabled = true", "C:\\Tools\\a.exe", "name = \"Door <secret-"] {
            assert!(sent.contains(kept), "{kept} missing: {sent}");
        }
        let back = r.restore(&r.text);
        assert_eq!(rule, back.text);
        assert!(back.dropped.is_empty() && back.invented.is_empty(), "{back:?}");
        assert_eq!("use dave@example.com and http://10.0.0.5/secret", r.restore(&r.request).text);
    }
}

#[test]
fn restored_values_fit_the_quotes_the_ai_used() {
    let _why = br_testwhy::why!("s20 F3/F4: a value put back into another kind of TOML string kept its old backslashes and quotes, and an unquoted number placeholder came back in quotes; restore writes the value for the string it lands in");
    let r = redact_for_send("", "a = 'password: C:\\x \"y\"'\nb = \"password: C:\\\\z\"\nc = 1234567890\n", "", true, &BasicTextRedactor);
    assert_eq!("a = 'password: <secret-1>'\nb = \"password: <secret-2>\"\nc = <secret-3>\n", r.text);
    let back = r.restore("a = \"<secret-1>\"\nb = '<secret-2>' # it's\nc = \"<secret-3>\"\nd = \"n <secret-3>\"");
    assert_eq!("a = \"C:\\\\x \\\"y\\\"\"\nb = 'C:\\z' # it's\nc = 1234567890\nd = \"n 1234567890\"", back.text);
}

#[test]
fn user_folder_is_hidden_and_comes_back_for_every_name() {
    let _why = br_testwhy::why!("s20 B8/F4: a user folder with non-ASCII letters was sent to the AI provider, and %USERPROFILE% stayed in program and write paths, which then failed as not absolute; the folder is matched in any case and slash style and the real path is put back");
    let folder = "C:\\Users\\L\u{ea} Minh";
    let rule = "a = \"C:\\\\Users\\\\L\u{ea} Minh\\\\a.ps1\"\nb = 'C:\\Users\\L\u{ea} Minh\\b.ps1'\nc = \"C:/Users/L\u{ea} Minh/c.ps1\"\nd = \"C:\\\\Users/L\u{ea} Minh\"\ne = \"%USERPROFILE%\\\\e\" # C:\\Users\\L\u{ea} Minh\\n\n";
    let r = redact_rule(rule, Some(folder), None);
    assert!(!r.text.contains("Minh"), "{}", r.text);
    assert!(r.text.contains("a = \"%USERPROFILE%\\\\a.ps1\""), "{}", r.text);
    assert!(r.text.contains("c = \"%USERPROFILE%/c.ps1\""), "{}", r.text);
    let back = r.restore(&r.text);
    assert_eq!(rule, back.text);
    assert!(back.dropped.is_empty());
    assert_eq!("x = '%USERPROFILE%'", redact_rule("y = 1", Some(folder), None).restore("x = '%USERPROFILE%'").text);

    let moved = r.restore("a = '%USERPROFILE%\\a.ps1'\nb = \"%USERPROFILE%\\\\b.ps1\"");
    assert_eq!("a = 'C:\\Users\\L\u{ea} Minh\\a.ps1'\nb = \"C:\\\\Users\\\\L\u{ea} Minh\\\\b.ps1\"", moved.text);

    let other_case = redact_rule("a = 'c:\\users\\l\u{ca} MINH\\a.ps1'", Some(folder), None);
    assert_eq!("a = '%USERPROFILE%\\a.ps1'", other_case.text);
    assert_eq!("a = 'C:\\Users\\L\u{ea} Minh\\a.ps1'", other_case.restore(&other_case.text).text);
}

#[test]
fn a_hidden_user_folder_is_reported_s21h_r3() {
    let _why = br_testwhy::why!("s21h review R3: only the number of secrets was reported, so a message with just the user folder replaced was sent without the preview that the consent text promises");
    let folder = "C:\\Users\\Ann";
    let hidden = redact_rule("a = 'C:\\Users\\Ann\\a.ps1'", Some(folder), None);
    assert_eq!(0, hidden.count);
    assert!(hidden.hides_user_folder());
    assert!(!redact_rule("a = 'D:\\a.ps1'", Some(folder), None).hides_user_folder());
}

#[test]
fn values_from_the_request_are_put_back_but_never_reported_missing() {
    let _why = br_testwhy::why!("s20 F3: an address typed in the AI Rule Assist request was sent as [redacted], so the AI could not use it; it is a placeholder that comes back in the answer, and leaving it out is not a dropped value");
    let r = redact_for_send("Door", "a = \"bob@example.com\"", "mail alice@example.com and bob@example.com", true, &BasicTextRedactor);
    assert_eq!("mail <secret-2> and <secret-1>", r.request);
    assert_eq!(2, r.count);
    let back = r.restore("a = \"<secret-1>\"");
    assert!(back.dropped.is_empty(), "{back:?}");
    assert_eq!("a = \"alice@example.com\"", r.restore("a = \"<secret-2>\"").text);
    assert_eq!(vec![1], r.restore("a = \"<secret-2>\"").dropped);
}

#[test]
fn ollama_ndjson_stream_yields_text_tool_calls_and_usage() {
    let _why = br_testwhy::why!("s09 verified 2026-12-21: review fix, native Ollama /api/chat NDJSON stream gives text, tool calls with object args, token counts; request goes to {base}/api/chat");
    use br_core::ai::chat_provider::ChatProvider;
    use br_core::ai::providers::OllamaChat;
    let body = "{\"message\":{\"role\":\"assistant\",\"content\":\"Hel\"},\"done\":false}\n{\"message\":{\"role\":\"assistant\",\"content\":\"lo\",\"tool_calls\":[{\"function\":{\"name\":\"search_history\",\"arguments\":{\"query\":\"x\"}}}]},\"done\":false}\n{\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":7,\"eval_count\":3}\n";
    let mut r = body.as_bytes();
    let mut seen = String::new();
    let turn = OllamaChat.read_stream(&mut r, &mut |t| seen.push_str(t), &br_core::cancel::CancelToken::none()).unwrap();
    assert_eq!(seen, "Hello");
    assert_eq!(turn.calls.len(), 1);
    assert_eq!(turn.calls[0].args.get("query").and_then(|v| v.as_str()), Some("x"));
    assert_eq!((turn.input_tokens, turn.output_tokens), (7, 3));
    assert_eq!(turn.stop_reason, "tool_calls");
}

#[test]
fn ollama_length_stop_is_reported_as_cut_off_b11() {
    let _why = br_testwhy::why!("0.7.1 B11: an Ollama answer that hit the length limit showed no cut-off notice; done_reason length is reported as max_tokens like the other providers do");
    use br_core::ai::chat_provider::ChatProvider;
    use br_core::ai::providers::OllamaChat;
    let read = |reason: &str| {
        let body = format!("{{\"message\":{{\"role\":\"assistant\",\"content\":\"Hi\"}},\"done\":false}}\n{{\"done\":true,\"done_reason\":\"{reason}\"}}\n");
        OllamaChat.read_stream(&mut body.as_bytes(), &mut |_| {}, &br_core::cancel::CancelToken::none()).unwrap().stop_reason
    };
    assert_eq!("max_tokens", read("length"));
    assert_eq!("stop", read("stop"));
}

#[test]
fn a_local_server_that_never_sends_the_body_times_out_b16() {
    let _why = br_testwhy::why!("0.7.1 B16: Local AI detect and probe hung for minutes on a server that sent headers and then nothing; the body has the probe time limit too, and Cancel ends the wait");
    use br_core::ai::local_ai::{PROBE_TIMEOUT, ProbeError, probe};
    use br_core::ai::provider_http::{HttpRequest, HttpResponse, HttpTransport, TransportError};
    use br_core::cancel::{CancelSource, CancelToken};
    use std::time::{Duration, Instant};
    struct Silent;
    impl std::io::Read for Silent {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            std::thread::sleep(PROBE_TIMEOUT * 4);
            Ok(0)
        }
    }
    struct Headers;
    impl HttpTransport for Headers {
        fn send(&self, _: HttpRequest, _: Duration, _: &CancelToken) -> Result<HttpResponse, TransportError> {
            Ok(HttpResponse { status: 200, headers: Vec::new(), body: Box::new(Silent) })
        }
    }
    let t = Instant::now();
    let r = probe(&Headers, "http://127.0.0.1:11434/v1", None, &CancelToken::none());
    assert!(matches!(r, Err(ProbeError::Timeout)), "{r:?}");
    assert!(t.elapsed() < PROBE_TIMEOUT * 3, "{:?}", t.elapsed());

    let ct = CancelSource::new();
    ct.cancel();
    let r = probe(&Headers, "http://127.0.0.1:11434/v1", None, &ct.token());
    assert!(matches!(r, Err(ProbeError::Cancelled)), "{r:?}");
}

#[test]
fn login_data_in_the_text_of_a_step_is_hidden_r5_1() {
    let _why = br_testwhy::why!("r5 1 (0.8.0): 'Bearer FAKE-token-Vb55' in the text of a rule step went to AI clients, only a header hid it; the value after Bearer, Basic, Token and after key names is hidden in every text");
    use br_core::ai::rule_assist::redact_for_mcp;
    let shown = |text: &str| {
        let rule = format!("[[rule]]\nname = \"r\"\n[[rule.step]]\npowershell = {{ command = '''{text}''' }}\n");
        let red = redact_for_mcp(&rule);
        assert_eq!(rule, red.restore(&red.text).text, "comes back whole");
        red.text
    };
    for (text, secret) in [
        ("say Bearer FAKE-token-Vb55 now", "FAKE-token-Vb55"),
        ("curl -H \"Authorization: Bearer fakefake\"", "fakefake"),
        ("Authorization: Basic dTpw", "dTpw"),
        ("Basic dTpwdw==", "dTpwdw"),
        ("Token ab12cd", "ab12cd"),
        ("X-Api-Key: fake", "fake"),
        ("@{ 'X-Auth-Token' = 'fake' }", "fake"),
        ("{\"access_token\": \"fake\"}", "fake"),
        ("PRIVATE-TOKEN: fake", "fake"),
        ("Cookie: sid=fake; b=fake2", "fake"),
        ("$signature = 'ab;cd'", "cd"),
        ("curl -H 'X-Api-Key: ab,cd&ef|gh'", "cd"),
        ("say Bearer ab12;cd34", "cd34"),
        ("Authorization: Digest username=\"me\"", "me\""),
    ] {
        let got = shown(text);
        assert!(!got.contains(secret), "{text} -> {got}");
    }
    for text in [
        "Basic settings are open", "the token expired yesterday", "Bearer {{ state.t }}", "signature = $args[0]",
        "Authorization: $h", "Token Expired", "a key press", "bearer token is missing", "{{ steps.a.token }}",
    ] {
        let got = shown(text);
        assert!(got.contains(text), "{text} -> {got}");
    }
}
