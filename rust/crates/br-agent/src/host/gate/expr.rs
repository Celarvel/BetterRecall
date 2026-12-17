// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Safe expression evaluator and `{{ }}` template renderer for Recall Gate.

use std::collections::HashMap;

use serde_json::{Map, Number, Value};

const MAX_EVAL_BUDGET: usize = 10_000;
const MAX_PARSE_DEPTH: usize = 64;

#[derive(Debug, Clone)]
pub struct Expr {
    root: Node,
}

#[derive(Debug, Clone)]
enum Node {
    Lit(Value),
    Ident(String),
    Field(Box<Node>, String),
    Index(Box<Node>, Box<Node>),
    Unary(UnaryOp, Box<Node>),
    Binary(BinaryOp, Box<Node>, Box<Node>),
    Call(BuiltinFn, Vec<Node>),
}

#[derive(Debug, Clone, Copy)]
enum UnaryOp {
    Not,
    Neg,
    Pos,
}

#[derive(Debug, Clone, Copy)]
enum BinaryOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
    StartsWith,
    EndsWith,
    Glob,
    Add,
    Sub,
    Mul,
    Div,
}

#[derive(Debug, Clone, Copy)]
enum BuiltinFn {
    Len,
    Contains,
    StartsWith,
    EndsWith,
    Glob,
}

#[derive(Debug, Clone)]
pub struct Template {
    raw: String,
    parts: Vec<TemplatePart>,
}

#[derive(Debug, Clone)]
enum TemplatePart {
    Literal(String),
    Expr(Expr),
}

pub struct EvalContext<'a> {
    pub payload: &'a Value,
    pub state: &'a HashMap<String, Value>,
    pub run_id: u64,
    pub rule_name: &'a str,
    pub run_start: i64,
    pub steps: &'a HashMap<String, Value>,
    pub locals: &'a HashMap<String, Value>,
    pub now: &'a str,
}

impl Expr {
    pub fn parse(src: &str) -> Result<Self, String> {
        let tokens = tokenize(src)?;
        let mut p = Parser {
            tokens: &tokens,
            pos: 0,
            depth: 0,
        };
        let root = p.parse_or()?;
        if p.pos < p.tokens.len() {
            return Err(format!("unexpected token {:?}", p.tokens[p.pos]));
        }
        Ok(Self { root })
    }

    pub fn eval(&self, ctx: &EvalContext<'_>) -> Result<Value, String> {
        let mut budget = MAX_EVAL_BUDGET;
        eval_node(&self.root, ctx, &mut budget)
    }

    pub fn eval_bool(&self, ctx: &EvalContext<'_>) -> Result<bool, String> {
        Ok(is_truthy(&self.eval(ctx)?))
    }
}

impl Template {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut parts = Vec::new();
        let mut rest = raw;
        while let Some(start) = rest.find("{{") {
            if start > 0 {
                parts.push(TemplatePart::Literal(rest[..start].to_string()));
            }
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                return Err("unclosed '{{' in template".to_string());
            };
            let expr_src = after[..end].trim();
            if expr_src.is_empty() {
                return Err("empty '{{ }}' in template".to_string());
            }
            let expr = Expr::parse(expr_src)?;
            parts.push(TemplatePart::Expr(expr));
            rest = &after[end + 2..];
        }
        if !rest.is_empty() {
            parts.push(TemplatePart::Literal(rest.to_string()));
        }
        Ok(Self {
            raw: raw.to_string(),
            parts,
        })
    }

    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn has_expr(&self) -> bool {
        self.parts
            .iter()
            .any(|p| matches!(p, TemplatePart::Expr(_)))
    }

    pub fn render(&self, ctx: &EvalContext<'_>) -> Result<String, String> {
        if self.parts.is_empty() {
            return Ok(String::new());
        }
        if self.parts.len() == 1
            && let TemplatePart::Literal(s) = &self.parts[0]
        {
            return Ok(s.clone());
        }
        let mut out = String::new();
        for part in &self.parts {
            match part {
                TemplatePart::Literal(s) => out.push_str(s),
                TemplatePart::Expr(e) => {
                    let v = e.eval(ctx)?;
                    out.push_str(&value_to_string(&v));
                }
            }
        }
        Ok(out)
    }
}

pub fn value_to_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => v.to_string(),
    }
}

pub fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub fn glob_match(pattern: &str, text: &str, case_insensitive: bool) -> bool {
    let p: Vec<char> = if case_insensitive {
        pattern.chars().flat_map(char::to_lowercase).collect()
    } else {
        pattern.chars().collect()
    };
    let t: Vec<char> = if case_insensitive {
        text.chars().flat_map(char::to_lowercase).collect()
    } else {
        text.chars().collect()
    };
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_p: Option<usize> = None;
    let mut star_t: usize = 0;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Comma,
    Plus,
    Minus,
    Star,
    Slash,
    Bang,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
}

fn tokenize(src: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        match c {
            '(' => {
                out.push(Token::LParen);
                i += 1;
            }
            ')' => {
                out.push(Token::RParen);
                i += 1;
            }
            '[' => {
                out.push(Token::LBracket);
                i += 1;
            }
            ']' => {
                out.push(Token::RBracket);
                i += 1;
            }
            '.' => {
                out.push(Token::Dot);
                i += 1;
            }
            ',' => {
                out.push(Token::Comma);
                i += 1;
            }
            '+' => {
                out.push(Token::Plus);
                i += 1;
            }
            '-' => {
                out.push(Token::Minus);
                i += 1;
            }
            '*' => {
                out.push(Token::Star);
                i += 1;
            }
            '/' => {
                out.push(Token::Slash);
                i += 1;
            }
            '=' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token::EqEq);
                    i += 2;
                } else {
                    return Err("expected '=='".to_string());
                }
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token::NotEq);
                    i += 2;
                } else {
                    out.push(Token::Bang);
                    i += 1;
                }
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token::Le);
                    i += 2;
                } else {
                    out.push(Token::Lt);
                    i += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    out.push(Token::Ge);
                    i += 2;
                } else {
                    out.push(Token::Gt);
                    i += 1;
                }
            }
            '&' => {
                if i + 1 < chars.len() && chars[i + 1] == '&' {
                    out.push(Token::AndAnd);
                    i += 2;
                } else {
                    return Err("expected '&&'".to_string());
                }
            }
            '|' => {
                if i + 1 < chars.len() && chars[i + 1] == '|' {
                    out.push(Token::OrOr);
                    i += 2;
                } else {
                    return Err("expected '||'".to_string());
                }
            }
            '"' | '\'' => {
                let quote = c;
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == '\\' {
                        i += 1;
                        if i >= chars.len() {
                            return Err("unterminated escape in string".to_string());
                        }
                        match chars[i] {
                            'n' => s.push('\n'),
                            'r' => s.push('\r'),
                            't' => s.push('\t'),
                            '\\' => s.push('\\'),
                            '"' => s.push('"'),
                            '\'' => s.push('\''),
                            other => s.push(other),
                        }
                        i += 1;
                    } else if ch == quote {
                        i += 1;
                        closed = true;
                        break;
                    } else {
                        s.push(ch);
                        i += 1;
                    }
                }
                if !closed {
                    return Err("unterminated string literal".to_string());
                }
                out.push(Token::Str(s));
            }
            d if d.is_ascii_digit() => {
                let start = i;
                let mut is_float = false;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                    is_float = true;
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                let text: String = chars[start..i].iter().collect();
                if is_float {
                    let f = text
                        .parse::<f64>()
                        .map_err(|_| format!("invalid float '{text}'"))?;
                    out.push(Token::Float(f));
                } else {
                    let n = text
                        .parse::<i64>()
                        .map_err(|_| format!("invalid integer '{text}'"))?;
                    out.push(Token::Int(n));
                }
            }
            a if a.is_ascii_alphabetic() || a == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                out.push(Token::Ident(ident));
            }
            other => return Err(format!("unexpected character '{other}'")),
        }
    }
    Ok(out)
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a Token> {
        let t = self.tokens.get(self.pos);
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err("expression nesting too deep".to_string());
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_or(&mut self) -> Result<Node, String> {
        self.enter()?;
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(Token::OrOr))
            || matches!(self.peek(), Some(Token::Ident(s)) if s == "or")
        {
            self.next();
            let right = self.parse_and()?;
            left = Node::Binary(BinaryOp::Or, Box::new(left), Box::new(right));
        }
        self.leave();
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Node, String> {
        self.enter()?;
        let mut left = self.parse_not()?;
        while matches!(self.peek(), Some(Token::AndAnd))
            || matches!(self.peek(), Some(Token::Ident(s)) if s == "and")
        {
            self.next();
            let right = self.parse_not()?;
            left = Node::Binary(BinaryOp::And, Box::new(left), Box::new(right));
        }
        self.leave();
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Node, String> {
        self.enter()?;
        let res = if matches!(self.peek(), Some(Token::Bang))
            || matches!(self.peek(), Some(Token::Ident(s)) if s == "not")
        {
            self.next();
            let inner = self.parse_not()?;
            Ok(Node::Unary(UnaryOp::Not, Box::new(inner)))
        } else {
            self.parse_cmp()
        };
        self.leave();
        res
    }

    fn parse_cmp(&mut self) -> Result<Node, String> {
        self.enter()?;
        let mut left = self.parse_add()?;
        while let Some(op) = self.peek_cmp_op() {
            self.next();
            let right = self.parse_add()?;
            left = Node::Binary(op, Box::new(left), Box::new(right));
        }
        self.leave();
        Ok(left)
    }

    fn peek_cmp_op(&self) -> Option<BinaryOp> {
        match self.peek()? {
            Token::EqEq => Some(BinaryOp::Eq),
            Token::NotEq => Some(BinaryOp::Ne),
            Token::Lt => Some(BinaryOp::Lt),
            Token::Le => Some(BinaryOp::Le),
            Token::Gt => Some(BinaryOp::Gt),
            Token::Ge => Some(BinaryOp::Ge),
            Token::Ident(s) => match s.as_str() {
                "contains" => Some(BinaryOp::Contains),
                "starts_with" => Some(BinaryOp::StartsWith),
                "ends_with" => Some(BinaryOp::EndsWith),
                "glob" => Some(BinaryOp::Glob),
                _ => None,
            },
            _ => None,
        }
    }

    fn parse_add(&mut self) -> Result<Node, String> {
        self.enter()?;
        let mut left = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => BinaryOp::Add,
                Some(Token::Minus) => BinaryOp::Sub,
                _ => break,
            };
            self.next();
            let right = self.parse_mul()?;
            left = Node::Binary(op, Box::new(left), Box::new(right));
        }
        self.leave();
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<Node, String> {
        self.enter()?;
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => BinaryOp::Mul,
                Some(Token::Slash) => BinaryOp::Div,
                _ => break,
            };
            self.next();
            let right = self.parse_unary()?;
            left = Node::Binary(op, Box::new(left), Box::new(right));
        }
        self.leave();
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Node, String> {
        self.enter()?;
        let res = match self.peek() {
            Some(Token::Minus) => {
                self.next();
                let inner = self.parse_unary()?;
                Ok(Node::Unary(UnaryOp::Neg, Box::new(inner)))
            }
            Some(Token::Plus) => {
                self.next();
                let inner = self.parse_unary()?;
                Ok(Node::Unary(UnaryOp::Pos, Box::new(inner)))
            }
            _ => self.parse_postfix(),
        };
        self.leave();
        res
    }

    fn parse_postfix(&mut self) -> Result<Node, String> {
        self.enter()?;
        let mut node = self.parse_primary()?;
        loop {
            match self.peek() {
                Some(Token::Dot) => {
                    self.next();
                    let Some(Token::Ident(field)) = self.next() else {
                        self.leave();
                        return Err("expected field name after '.'".to_string());
                    };
                    node = Node::Field(Box::new(node), field.clone());
                }
                Some(Token::LBracket) => {
                    self.next();
                    let idx = self.parse_or()?;
                    if !matches!(self.next(), Some(Token::RBracket)) {
                        self.leave();
                        return Err("expected ']'".to_string());
                    }
                    node = Node::Index(Box::new(node), Box::new(idx));
                }
                _ => break,
            }
        }
        self.leave();
        Ok(node)
    }

    fn parse_primary(&mut self) -> Result<Node, String> {
        let Some(tok) = self.next() else {
            return Err("unexpected end of expression".to_string());
        };
        match tok {
            Token::Int(n) => Ok(Node::Lit(Value::Number(Number::from(*n)))),
            Token::Float(f) => Number::from_f64(*f)
                .map(|n| Node::Lit(Value::Number(n)))
                .ok_or_else(|| "invalid float literal".to_string()),
            Token::Str(s) => Ok(Node::Lit(Value::String(s.clone()))),
            Token::LParen => {
                let inner = self.parse_or()?;
                if !matches!(self.next(), Some(Token::RParen)) {
                    return Err("expected ')'".to_string());
                }
                Ok(inner)
            }
            Token::Ident(name) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.next();
                    let (func, expected) = match name.as_str() {
                        "len" => (BuiltinFn::Len, 1usize),
                        "contains" => (BuiltinFn::Contains, 2usize),
                        "starts_with" => (BuiltinFn::StartsWith, 2usize),
                        "ends_with" => (BuiltinFn::EndsWith, 2usize),
                        "glob" => (BuiltinFn::Glob, 2usize),
                        other => return Err(format!("unknown function '{other}'")),
                    };
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            args.push(self.parse_or()?);
                            if matches!(self.peek(), Some(Token::Comma)) {
                                self.next();
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return Err(format!("expected ')' after {name} arguments"));
                    }
                    if args.len() != expected {
                        return Err(format!(
                            "function '{name}' expects {expected} argument(s), got {}",
                            args.len()
                        ));
                    }
                    return Ok(Node::Call(func, args));
                }
                match name.as_str() {
                    "true" => Ok(Node::Lit(Value::Bool(true))),
                    "false" => Ok(Node::Lit(Value::Bool(false))),
                    "null" => Ok(Node::Lit(Value::Null)),
                    _ => Ok(Node::Ident(name.clone())),
                }
            }
            other => Err(format!("unexpected token {other:?}")),
        }
    }
}

fn spend(budget: &mut usize) -> Result<(), String> {
    if *budget == 0 {
        return Err("expression step budget exceeded".to_string());
    }
    *budget -= 1;
    Ok(())
}

fn eval_node(node: &Node, ctx: &EvalContext<'_>, budget: &mut usize) -> Result<Value, String> {
    spend(budget)?;
    match node {
        Node::Lit(v) => Ok(v.clone()),
        Node::Ident(name) => {
            if let Some(v) = ctx.locals.get(name) {
                return Ok(v.clone());
            }
            match name.as_str() {
                "payload" => Ok(ctx.payload.clone()),
                "state" => {
                    let mut m = Map::new();
                    for (k, v) in ctx.state {
                        m.insert(k.clone(), v.clone());
                    }
                    Ok(Value::Object(m))
                }
                "run" => {
                    let mut m = Map::new();
                    m.insert("id".to_string(), Value::Number(Number::from(ctx.run_id)));
                    m.insert("rule".to_string(), Value::String(ctx.rule_name.to_string()));
                    m.insert(
                        "start".to_string(),
                        Value::Number(Number::from(ctx.run_start)),
                    );
                    Ok(Value::Object(m))
                }
                "steps" => {
                    let mut m = Map::new();
                    for (k, v) in ctx.steps {
                        let mut entry = Map::new();
                        entry.insert("result".to_string(), v.clone());
                        m.insert(k.clone(), Value::Object(entry));
                    }
                    Ok(Value::Object(m))
                }
                "now" => Ok(Value::String(ctx.now.to_string())),
                _ => Ok(Value::Null),
            }
        }
        Node::Field(target, field) => {
            let base = eval_node(target, ctx, budget)?;
            match base {
                Value::Object(map) => Ok(map.get(field).cloned().unwrap_or(Value::Null)),
                _ => Ok(Value::Null),
            }
        }
        Node::Index(target, idx) => {
            let base = eval_node(target, ctx, budget)?;
            let key = eval_node(idx, ctx, budget)?;
            match (base, key) {
                (Value::Array(arr), Value::Number(n)) => {
                    if let Some(i) = n.as_u64() {
                        Ok(arr.get(i as usize).cloned().unwrap_or(Value::Null))
                    } else {
                        Ok(Value::Null)
                    }
                }
                (Value::Object(map), Value::String(k)) => {
                    Ok(map.get(&k).cloned().unwrap_or(Value::Null))
                }
                _ => Ok(Value::Null),
            }
        }
        Node::Unary(op, inner) => {
            let v = eval_node(inner, ctx, budget)?;
            match op {
                UnaryOp::Not => Ok(Value::Bool(!is_truthy(&v))),
                UnaryOp::Neg => {
                    if let Some(i) = v.as_i64() {
                        i.checked_neg()
                            .map(|n| Value::Number(Number::from(n)))
                            .ok_or_else(|| "integer overflow".to_string())
                    } else if let Some(f) = v.as_f64() {
                        num_f64(-f)
                    } else {
                        Err("unary '-' requires a number".to_string())
                    }
                }
                UnaryOp::Pos => {
                    if v.is_number() {
                        Ok(v)
                    } else {
                        Err("unary '+' requires a number".to_string())
                    }
                }
            }
        }
        Node::Binary(BinaryOp::Or, l, r) => {
            let lv = eval_node(l, ctx, budget)?;
            if is_truthy(&lv) {
                Ok(Value::Bool(true))
            } else {
                Ok(Value::Bool(is_truthy(&eval_node(r, ctx, budget)?)))
            }
        }
        Node::Binary(BinaryOp::And, l, r) => {
            let lv = eval_node(l, ctx, budget)?;
            if !is_truthy(&lv) {
                Ok(Value::Bool(false))
            } else {
                Ok(Value::Bool(is_truthy(&eval_node(r, ctx, budget)?)))
            }
        }
        Node::Binary(op, l, r) => {
            let lv = eval_node(l, ctx, budget)?;
            let rv = eval_node(r, ctx, budget)?;
            eval_binary(*op, &lv, &rv)
        }
        Node::Call(func, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval_node(a, ctx, budget)?);
            }
            match func {
                BuiltinFn::Len => {
                    let n = match &vals[0] {
                        Value::String(s) => s.chars().count(),
                        Value::Array(a) => a.len(),
                        Value::Object(o) => o.len(),
                        _ => 0,
                    };
                    Ok(Value::Number(Number::from(n as u64)))
                }
                BuiltinFn::Contains => eval_binary(BinaryOp::Contains, &vals[0], &vals[1]),
                BuiltinFn::StartsWith => eval_binary(BinaryOp::StartsWith, &vals[0], &vals[1]),
                BuiltinFn::EndsWith => eval_binary(BinaryOp::EndsWith, &vals[0], &vals[1]),
                BuiltinFn::Glob => eval_binary(BinaryOp::Glob, &vals[0], &vals[1]),
            }
        }
    }
}

fn num_f64(f: f64) -> Result<Value, String> {
    if !f.is_finite() {
        return Err("non-finite number".to_string());
    }
    Number::from_f64(f)
        .map(Value::Number)
        .ok_or_else(|| "invalid float result".to_string())
}

fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => {
            if let (Some(ia), Some(ib)) = (na.as_i64(), nb.as_i64()) {
                ia == ib
            } else if let (Some(fa), Some(fb)) = (na.as_f64(), nb.as_f64()) {
                fa == fb
            } else {
                false
            }
        }
        _ => a == b,
    }
}

fn compare_values(a: &Value, b: &Value) -> Result<std::cmp::Ordering, String> {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => {
            if let (Some(ia), Some(ib)) = (na.as_i64(), nb.as_i64()) {
                Ok(ia.cmp(&ib))
            } else if let (Some(fa), Some(fb)) = (na.as_f64(), nb.as_f64()) {
                fa.partial_cmp(&fb)
                    .ok_or_else(|| "cannot compare NaN".to_string())
            } else {
                Err("invalid numeric comparison".to_string())
            }
        }
        (Value::String(sa), Value::String(sb)) => Ok(sa.cmp(sb)),
        _ => Err("ordered comparison requires matching numbers or strings".to_string()),
    }
}

fn eval_binary(op: BinaryOp, lv: &Value, rv: &Value) -> Result<Value, String> {
    match op {
        BinaryOp::Eq => Ok(Value::Bool(values_equal(lv, rv))),
        BinaryOp::Ne => Ok(Value::Bool(!values_equal(lv, rv))),
        BinaryOp::Lt => Ok(Value::Bool(compare_values(lv, rv)?.is_lt())),
        BinaryOp::Le => Ok(Value::Bool(compare_values(lv, rv)?.is_le())),
        BinaryOp::Gt => Ok(Value::Bool(compare_values(lv, rv)?.is_gt())),
        BinaryOp::Ge => Ok(Value::Bool(compare_values(lv, rv)?.is_ge())),
        BinaryOp::Contains => match (lv, rv) {
            (Value::String(h), Value::String(n)) => {
                Ok(Value::Bool(h.to_lowercase().contains(&n.to_lowercase())))
            }
            (Value::Array(arr), item) => Ok(Value::Bool(arr.iter().any(|x| values_equal(x, item)))),
            _ => Ok(Value::Bool(false)),
        },
        BinaryOp::StartsWith => match (lv, rv) {
            (Value::String(h), Value::String(p)) => Ok(Value::Bool(
                h.to_lowercase().starts_with(&p.to_lowercase()),
            )),
            _ => Ok(Value::Bool(false)),
        },
        BinaryOp::EndsWith => match (lv, rv) {
            (Value::String(h), Value::String(p)) => {
                Ok(Value::Bool(h.to_lowercase().ends_with(&p.to_lowercase())))
            }
            _ => Ok(Value::Bool(false)),
        },
        BinaryOp::Glob => match (lv, rv) {
            (Value::String(text), Value::String(pat)) => {
                Ok(Value::Bool(glob_match(pat, text, true)))
            }
            _ => Ok(Value::Bool(false)),
        },
        BinaryOp::Add => match (lv, rv) {
            (Value::String(a), b) => Ok(Value::String(format!("{a}{}", value_to_string(b)))),
            (a, Value::String(b)) => Ok(Value::String(format!("{}{b}", value_to_string(a)))),
            (Value::Number(na), Value::Number(nb)) => {
                if let (Some(ia), Some(ib)) = (na.as_i64(), nb.as_i64()) {
                    ia.checked_add(ib)
                        .map(|n| Value::Number(Number::from(n)))
                        .ok_or_else(|| "integer overflow".to_string())
                } else if let (Some(fa), Some(fb)) = (na.as_f64(), nb.as_f64()) {
                    num_f64(fa + fb)
                } else {
                    Err("invalid addition".to_string())
                }
            }
            _ => Err("'+' requires numbers or strings".to_string()),
        },
        BinaryOp::Sub => match (lv, rv) {
            (Value::Number(na), Value::Number(nb)) => {
                if let (Some(ia), Some(ib)) = (na.as_i64(), nb.as_i64()) {
                    ia.checked_sub(ib)
                        .map(|n| Value::Number(Number::from(n)))
                        .ok_or_else(|| "integer overflow".to_string())
                } else if let (Some(fa), Some(fb)) = (na.as_f64(), nb.as_f64()) {
                    num_f64(fa - fb)
                } else {
                    Err("invalid subtraction".to_string())
                }
            }
            _ => Err("'-' requires numbers".to_string()),
        },
        BinaryOp::Mul => match (lv, rv) {
            (Value::Number(na), Value::Number(nb)) => {
                if let (Some(ia), Some(ib)) = (na.as_i64(), nb.as_i64()) {
                    ia.checked_mul(ib)
                        .map(|n| Value::Number(Number::from(n)))
                        .ok_or_else(|| "integer overflow".to_string())
                } else if let (Some(fa), Some(fb)) = (na.as_f64(), nb.as_f64()) {
                    num_f64(fa * fb)
                } else {
                    Err("invalid multiplication".to_string())
                }
            }
            _ => Err("'*' requires numbers".to_string()),
        },
        BinaryOp::Div => match (lv, rv) {
            (Value::Number(na), Value::Number(nb)) => {
                let fb = nb.as_f64().ok_or_else(|| "invalid divisor".to_string())?;
                if fb == 0.0 {
                    return Err("division by zero".to_string());
                }
                if let (Some(ia), Some(ib)) = (na.as_i64(), nb.as_i64())
                    && ia % ib == 0
                {
                    return ia
                        .checked_div(ib)
                        .map(|n| Value::Number(Number::from(n)))
                        .ok_or_else(|| "integer overflow".to_string());
                }
                let fa = na.as_f64().ok_or_else(|| "invalid dividend".to_string())?;
                num_f64(fa / fb)
            }
            _ => Err("'/' requires numbers".to_string()),
        },
        BinaryOp::Or | BinaryOp::And => unreachable!(),
    }
}
