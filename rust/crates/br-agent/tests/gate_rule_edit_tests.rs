// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Single-rule edits used by the MCP gate_set / gate_delete tools.

use br_agent::host::gate::RuleSet;
use br_agent::host::gate_host::{delete_rule, replace_rule, rule_text};

const FULL: &str = "version = 1\n\n# first rule\n[[rule]]\nname = \"a\"\n[rule.trigger]\napp_switch = true\n[[rule.step]]\nipc = \"pause 5m\"\n\n[[rule]]\nname = \"b\"\n[rule.trigger]\ncapture = true\n[[rule.step]]\nnotify = { text = \"B\" }\n";

fn rule(name: &str, trigger: &str, steps: &[&str]) -> String {
    let mut s = format!("[[rule]]\nname = \"{name}\"\n[rule.trigger]\n{trigger}\n");
    for st in steps {
        s.push_str(&format!("[[rule.step]]\n{st}\n"));
    }
    s
}

#[test]
fn replace_then_add_keeps_each_rules_tables_together() {
    let _why = br_testwhy::why!("v061 gate_set: replace_rule moved parsed sub-tables with their own positions, so after a replace + add the triggers and steps of different rules interleaved under the wrong [[rule]] headers; fix gives the incoming rule one position (place_tables)");
    assert!(RuleSet::parse(FULL).is_ok());
    let a2 = rule("a", "idle = true", &["ipc = \"pause 10m\"", "notify = { text = \"A3\" }"]);
    let (t, name, added) = replace_rule(FULL, &a2).unwrap();
    assert_eq!((name.as_str(), added), ("a", false));
    assert!(t.contains("# first rule"), "leading comment of the replaced rule kept:\n{t}");
    let c = rule("c", "app_switch = true", &["notify = { text = \"C\" }"]);
    let (t2, name2, added2) = replace_rule(&t, &c).unwrap();
    assert_eq!((name2.as_str(), added2), ("c", true));
    if let Err(e) = RuleSet::parse(&t2) {
        panic!("rules after edits do not parse: {e:?}\n{t2}");
    }
    let got_a = rule_text(&t2, "a").unwrap();
    assert!(got_a.contains("idle = true") && got_a.contains("pause 10m") && got_a.contains("A3") && !got_a.contains("\"C\""), "rule a:\n{got_a}\nfull:\n{t2}");
    let got_b = rule_text(&t2, "b").unwrap();
    assert!(got_b.contains("capture = true") && got_b.contains("\"B\"") && !got_b.contains("pause"), "rule b:\n{got_b}\nfull:\n{t2}");
    let got_c = rule_text(&t2, "c").unwrap();
    assert!(got_c.contains("app_switch = true") && got_c.contains("\"C\"") && !got_c.contains("idle"), "rule c:\n{got_c}\nfull:\n{t2}");
    let t3 = delete_rule(&t2, "a").unwrap();
    assert!(rule_text(&t3, "a").is_none() && rule_text(&t3, "b").is_some() && rule_text(&t3, "c").is_some(), "after delete:\n{t3}");
    assert!(RuleSet::parse(&t3).is_ok(), "after delete:\n{t3}");
}

#[test]
fn rules_cannot_use_thumb_or_timeline() {
    let _why = br_testwhy::why!("M5, M15 (0.8.0): a rule could read a stored picture with thumb and send it without the screenshot switch and question, and timeline saved but always failed; both are refused when a rule is saved, unchanged saved rules still load");
    let set = |step: &str| RuleSet::parse(&format!("version = 1\n[[rule]]\nname = \"r\"\ntrigger = {{ manual = true }}\nstep = [{step}]\n")).unwrap();
    for step in [
        "{ ipc = \"thumb s_1 320\" }",
        "{ ipc = { line = \" THUMB {{ payload.id }}\" } }",
        "{ ipc = \"timeline\" }",
        "{ parallel = [[{ ipc = \"thumb s_1\" }]] }",
        "{ for_each = \"payload.items\", do = [{ ipc = \"thumb s_1\" }] }",
        "{ ipc = \"status\", on_error = [{ ipc = \"thumb s_1\" }] }",
    ] {
        let rules = set(step);
        let refused = rules.new_refused_commands(None);
        assert_eq!(1, refused.len(), "{step}");
        assert!(refused[0].starts_with("Rule 'r': Rules can't use the command '"), "{refused:?}");
        assert!(rules.new_refused_commands(Some(&rules)).is_empty(), "{step}");
    }
    assert!(set("{ ipc = \"get s_1\" }").new_refused_commands(None).is_empty());
}
