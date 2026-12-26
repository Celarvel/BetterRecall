// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Recall Gate docs examples must parse with the real rules parser.

use br_agent::host::gate::RuleSet;

fn toml_blocks(md: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    for line in md.lines() {
        let t = line.trim_end();
        match (&mut cur, t) {
            (None, "```toml") => cur = Some(String::new()),
            (Some(_), "```") => out.push(cur.take().unwrap_or_default()),
            (Some(buf), _) => {
                buf.push_str(t);
                buf.push('\n');
            }
            _ => {}
        }
    }
    out
}

#[test]
fn code_docs_examples_parse() {
    let _why = br_testwhy::why!("v061: Recall Gate code docs (docs/system/recall-gate/code.md, also served by MCP gate_docs) must only show TOML the parser accepts; checked against RuleSet::parse");
    let md = include_str!("../../../../docs/system/recall-gate/code.md");
    let blocks = toml_blocks(md);
    assert!(blocks.len() >= 2, "expected toml examples in code.md");
    for b in blocks {
        if let Err(errs) = RuleSet::parse(&b) {
            panic!("docs example does not parse: {errs:?}\n{b}");
        }
    }
}

#[test]
fn mcp_docs_examples_parse() {
    let _why = br_testwhy::why!("v061: compressed agent docs (docs/system/recall-gate/code.mcp.md, returned by MCP gate_docs) must only show TOML the parser accepts; checked against RuleSet::parse");
    let md = include_str!("../../../../docs/system/recall-gate/code.mcp.md");
    let blocks = toml_blocks(md);
    assert!(blocks.len() >= 2, "expected toml examples in code.mcp.md");
    for b in blocks {
        if let Err(errs) = RuleSet::parse(&b) {
            panic!("agent docs example does not parse: {errs:?}\n{b}");
        }
    }
}

#[test]
fn rules_that_run_programs_are_found_h1() {
    let _why = br_testwhy::why!("H1: a rule with a PowerShell, program or pipe step can send captures anywhere, but the no-network guarantee read On; enabled rules with such a step, also inside other steps, are reported");
    let rules = |enabled: bool, step: &str| {
        let text = format!("version = 1\n[[rule]]\nname = \"a\"\nenabled = {enabled}\ntrigger = {{ manual = true }}\nstep = [{step}]\n");
        RuleSet::parse(&text).unwrap_or_else(|e| panic!("{step}: {e:?}")).runs_programs()
    };
    let shell = r#"{ powershell = { command = "Get-Date" } }"#;
    assert!(rules(true, shell) && !rules(false, shell));
    assert!(rules(true, &format!(r#"{{ parallel = [[{{ sleep = "1s" }}], [{shell}]] }}"#)));
    assert!(rules(true, &format!(r#"{{ sleep = "1s", on_error = [{shell}] }}"#)));
    assert!(!rules(true, r#"{ notify = { title = "a", text = "b" } }"#));
}
