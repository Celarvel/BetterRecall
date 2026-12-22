// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) Celarvel

//! Safe expression evaluator and `{{ }}` template renderer for Recall Gate.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, Write};

use serde_json::{Map, Number, Value};

const MAX_EVAL_BUDGET: usize = 10_000;
const MAX_PARSE_DEPTH: usize = 64;
const MAX_AST_NODES: usize = 2_000;
const MAX_AST_DEPTH: usize = 256;
const MAX_ROOT_SERIALIZED_BYTES: usize = 64 * 1024;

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
            nodes: 0,
        };
        let root = p.parse_or()?;
        if p.pos < p.tokens.len() {
            return Err(format!("unexpected token {:?}", p.tokens[p.pos]));
        }
        if ast_depth(&root) > MAX_AST_DEPTH {
            return Err("expression AST too deep".to_string());
        }
        Ok(Self { root })
    }

    pub fn eval(&self, ctx: &EvalContext<'_>) -> Result<Value, String> {
        let mut budget = MAX_EVAL_BUDGET;
        eval_node(&self.root, ctx, &mut budget, 0).map(Cow::into_owned)
    }

    pub fn eval_bool(&self, ctx: &EvalContext<'_>) -> Result<bool, String> {
        let mut budget = MAX_EVAL_BUDGET;
        let v = eval_node(&self.root, ctx, &mut budget, 0)?;
        Ok(is_truthy(&v))
    }

    // PRIVACY: lists the values whose text can reach the result; comparisons, maths and functions only give numbers or true/false.
    pub fn roots(&self, out: &mut Vec<ExprRoot>) {
        let mut stack: Vec<&Node> = vec![&self.root];
        while let Some(node) = stack.pop() {
            match node {
                Node::Lit(_) => {}
                Node::Ident(name) => out.push(ExprRoot { name: name.clone(), field: None }),
                Node::Field(target, field) => {
                    if let Node::Ident(root) = target.as_ref() {
                        out.push(ExprRoot { name: root.clone(), field: Some(field.clone()) });
                    } else {
                        stack.push(target);
                    }
                }
                Node::Index(a, b) | Node::Binary(BinaryOp::Add, a, b) => {
                    stack.push(a);
                    stack.push(b);
                }
                Node::Unary(..) | Node::Binary(..) | Node::Call(..) => {}
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExprRoot {
    pub name: String,
    pub field: Option<String>,
}

fn ast_depth(root: &Node) -> usize {
    let mut stack: Vec<(&Node, usize)> = vec![(root, 1)];
    let mut max_d = 1usize;
    while let Some((node, d)) = stack.pop() {
        if d > max_d {
            max_d = d;
        }
        if max_d > MAX_AST_DEPTH {
            return max_d;
        }
        match node {
            Node::Lit(_) | Node::Ident(_) => {}
            Node::Field(a, _) | Node::Unary(_, a) => stack.push((a, d + 1)),
            Node::Index(a, b) | Node::Binary(_, a, b) => {
                stack.push((a, d + 1));
                stack.push((b, d + 1));
            }
            Node::Call(_, args) => {
                for a in args {
                    stack.push((a, d + 1));
                }
            }
        }
    }
    max_d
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

    pub fn roots(&self) -> Vec<ExprRoot> {
        let mut out = Vec::new();
        for p in &self.parts {
            if let TemplatePart::Expr(e) = p {
                e.roots(&mut out);
            }
        }
        out
    }

    pub fn literal_prefix(&self) -> &str {
        match self.parts.first() {
            Some(TemplatePart::Literal(s)) => s,
            _ => "",
        }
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
    nodes: usize,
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

    fn bump_node(&mut self) -> Result<(), String> {
        self.nodes += 1;
        if self.nodes > MAX_AST_NODES {
            return Err("expression exceeds node limit".to_string());
        }
        Ok(())
    }

    fn parse_or(&mut self) -> Result<Node, String> {
        self.enter()?;
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(Token::OrOr))
            || matches!(self.peek(), Some(Token::Ident(s)) if s == "or")
        {
            self.next();
            self.bump_node()?;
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
            self.bump_node()?;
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
            self.bump_node()?;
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
            self.bump_node()?;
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
            self.bump_node()?;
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
            self.bump_node()?;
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
                self.bump_node()?;
                let inner = self.parse_unary()?;
                Ok(Node::Unary(UnaryOp::Neg, Box::new(inner)))
            }
            Some(Token::Plus) => {
                self.next();
                self.bump_node()?;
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
                    self.bump_node()?;
                    let Some(Token::Ident(field)) = self.next() else {
                        self.leave();
                        return Err("expected field name after '.'".to_string());
                    };
                    node = Node::Field(Box::new(node), field.clone());
                }
                Some(Token::LBracket) => {
                    self.next();
                    self.bump_node()?;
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
        self.bump_node()?;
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

fn eval_node<'a>(
    node: &Node,
    ctx: &'a EvalContext<'a>,
    budget: &mut usize,
    depth: usize,
) -> Result<Cow<'a, Value>, String> {
    if depth > MAX_AST_DEPTH {
        return Err("expression nesting too deep".to_string());
    }
    spend(budget)?;
    match node {
        Node::Lit(v) => Ok(Cow::Owned(v.clone())),
        Node::Ident(name) => {
            if let Some(v) = ctx.locals.get(name) {
                return Ok(Cow::Borrowed(v));
            }
            match name.as_str() {
                "payload" => Ok(Cow::Borrowed(ctx.payload)),
                "state" => {
                    check_serialized_cap(ctx.state, MAX_ROOT_SERIALIZED_BYTES, "state")?;
                    let mut m = Map::new();
                    for (k, v) in ctx.state {
                        m.insert(k.clone(), v.clone());
                    }
                    Ok(Cow::Owned(Value::Object(m)))
                }
                "run" => {
                    let mut m = Map::new();
                    m.insert("id".to_string(), Value::Number(Number::from(ctx.run_id)));
                    m.insert("rule".to_string(), Value::String(ctx.rule_name.to_string()));
                    m.insert(
                        "start".to_string(),
                        Value::Number(Number::from(ctx.run_start)),
                    );
                    Ok(Cow::Owned(Value::Object(m)))
                }
                "steps" => {
                    let wrapper_overhead = ctx.steps.len().saturating_mul(12);
                    check_serialized_cap(
                        ctx.steps,
                        MAX_ROOT_SERIALIZED_BYTES.saturating_sub(wrapper_overhead),
                        "steps",
                    )?;
                    let mut m = Map::new();
                    for (k, v) in ctx.steps {
                        let mut entry = Map::new();
                        entry.insert("result".to_string(), v.clone());
                        m.insert(k.clone(), Value::Object(entry));
                    }
                    Ok(Cow::Owned(Value::Object(m)))
                }
                "now" => Ok(Cow::Owned(Value::String(ctx.now.to_string()))),
                _ => Ok(Cow::Owned(Value::Null)),
            }
        }
        Node::Field(target, field) => {
            if let Node::Ident(root) = target.as_ref()
                && !ctx.locals.contains_key(root)
            {
                if root == "state" {
                    return Ok(ctx
                        .state
                        .get(field)
                        .map(Cow::Borrowed)
                        .unwrap_or(Cow::Owned(Value::Null)));
                }
                if root == "run" {
                    return Ok(Cow::Owned(match field.as_str() {
                        "id" => Value::Number(Number::from(ctx.run_id)),
                        "rule" => Value::String(ctx.rule_name.to_string()),
                        "start" => Value::Number(Number::from(ctx.run_start)),
                        _ => Value::Null,
                    }));
                }
            }
            if field == "result"
                && let Node::Field(inner, step_id) = target.as_ref()
                && let Node::Ident(root) = inner.as_ref()
                && root == "steps"
                && !ctx.locals.contains_key("steps")
            {
                return Ok(ctx
                    .steps
                    .get(step_id)
                    .map(Cow::Borrowed)
                    .unwrap_or(Cow::Owned(Value::Null)));
            }
            let base = eval_node(target, ctx, budget, depth + 1)?;
            match base {
                Cow::Borrowed(Value::Object(map)) => Ok(map
                    .get(field)
                    .map(Cow::Borrowed)
                    .unwrap_or(Cow::Owned(Value::Null))),
                Cow::Owned(Value::Object(mut map)) => {
                    Ok(Cow::Owned(map.remove(field).unwrap_or(Value::Null)))
                }
                _ => Ok(Cow::Owned(Value::Null)),
            }
        }
        Node::Index(target, idx) => {
            let base = eval_node(target, ctx, budget, depth + 1)?;
            let key = eval_node(idx, ctx, budget, depth + 1)?;
            match (base, key.as_ref()) {
                (Cow::Borrowed(Value::Array(arr)), Value::Number(n)) => {
                    if let Some(i) = n.as_u64() {
                        Ok(arr
                            .get(i as usize)
                            .map(Cow::Borrowed)
                            .unwrap_or(Cow::Owned(Value::Null)))
                    } else {
                        Ok(Cow::Owned(Value::Null))
                    }
                }
                (Cow::Owned(mut arr_val), Value::Number(n)) => {
                    if let Value::Array(ref mut arr) = arr_val
                        && let Some(i) = n.as_u64()
                        && (i as usize) < arr.len()
                    {
                        return Ok(Cow::Owned(arr.swap_remove(i as usize)));
                    }
                    Ok(Cow::Owned(Value::Null))
                }
                (Cow::Borrowed(Value::Object(map)), Value::String(k)) => Ok(map
                    .get(k)
                    .map(Cow::Borrowed)
                    .unwrap_or(Cow::Owned(Value::Null))),
                (Cow::Owned(Value::Object(mut map)), Value::String(k)) => {
                    Ok(Cow::Owned(map.remove(k).unwrap_or(Value::Null)))
                }
                _ => Ok(Cow::Owned(Value::Null)),
            }
        }
        Node::Unary(op, inner) => {
            let v = eval_node(inner, ctx, budget, depth + 1)?;
            match op {
                UnaryOp::Not => Ok(Cow::Owned(Value::Bool(!is_truthy(&v)))),
                UnaryOp::Neg => {
                    if let Some(i) = v.as_i64() {
                        i.checked_neg()
                            .map(|n| Cow::Owned(Value::Number(Number::from(n))))
                            .ok_or_else(|| "integer overflow".to_string())
                    } else if let Some(f) = v.as_f64() {
                        num_f64(-f).map(Cow::Owned)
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
            let lv = eval_node(l, ctx, budget, depth + 1)?;
            if is_truthy(&lv) {
                Ok(Cow::Owned(Value::Bool(true)))
            } else {
                let rv = eval_node(r, ctx, budget, depth + 1)?;
                Ok(Cow::Owned(Value::Bool(is_truthy(&rv))))
            }
        }
        Node::Binary(BinaryOp::And, l, r) => {
            let lv = eval_node(l, ctx, budget, depth + 1)?;
            if !is_truthy(&lv) {
                Ok(Cow::Owned(Value::Bool(false)))
            } else {
                let rv = eval_node(r, ctx, budget, depth + 1)?;
                Ok(Cow::Owned(Value::Bool(is_truthy(&rv))))
            }
        }
        Node::Binary(op, l, r) => {
            let lv = eval_node(l, ctx, budget, depth + 1)?;
            let rv = eval_node(r, ctx, budget, depth + 1)?;
            eval_binary(*op, &lv, &rv).map(Cow::Owned)
        }
        Node::Call(BuiltinFn::Len, args) => {
            if let Some(Node::Ident(name)) = args.first()
                && !ctx.locals.contains_key(name)
            {
                match name.as_str() {
                    "state" => {
                        return Ok(Cow::Owned(Value::Number(Number::from(
                            ctx.state.len() as u64,
                        ))));
                    }
                    "steps" => {
                        return Ok(Cow::Owned(Value::Number(Number::from(
                            ctx.steps.len() as u64,
                        ))));
                    }
                    "run" => {
                        return Ok(Cow::Owned(Value::Number(Number::from(3u64))));
                    }
                    _ => {}
                }
            }
            let val = eval_node(&args[0], ctx, budget, depth + 1)?;
            let n = match val.as_ref() {
                Value::String(s) => s.chars().count(),
                Value::Array(a) => a.len(),
                Value::Object(o) => o.len(),
                _ => 0,
            };
            Ok(Cow::Owned(Value::Number(Number::from(n as u64))))
        }
        Node::Call(func, args) => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval_node(a, ctx, budget, depth + 1)?);
            }
            match func {
                BuiltinFn::Len => unreachable!(),
                BuiltinFn::Contains => {
                    eval_binary(BinaryOp::Contains, &vals[0], &vals[1]).map(Cow::Owned)
                }
                BuiltinFn::StartsWith => {
                    eval_binary(BinaryOp::StartsWith, &vals[0], &vals[1]).map(Cow::Owned)
                }
                BuiltinFn::EndsWith => {
                    eval_binary(BinaryOp::EndsWith, &vals[0], &vals[1]).map(Cow::Owned)
                }
                BuiltinFn::Glob => eval_binary(BinaryOp::Glob, &vals[0], &vals[1]).map(Cow::Owned),
            }
        }
    }
}

struct CapCounter {
    used: usize,
    cap: usize,
}

impl Write for CapCounter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.used = self.used.saturating_add(buf.len());
        if self.used > self.cap {
            return Err(io::Error::other("cap exceeded"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn check_serialized_cap<T: serde::Serialize>(
    value: &T,
    cap: usize,
    label: &str,
) -> Result<(), String> {
    let mut counter = CapCounter { used: 0, cap };
    serde_json::to_writer(&mut counter, value)
        .map_err(|_| format!("{label} exceeds 64 KB limit"))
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
                if let (Some(ia), Some(ib)) = (na.as_i64(), nb.as_i64()) {
                    if ib == 0 {
                        return Err("division by zero".to_string());
                    }
                    let Some(rem) = ia.checked_rem(ib) else {
                        return Err("integer overflow".to_string());
                    };
                    if rem == 0 {
                        return ia
                            .checked_div(ib)
                            .map(|n| Value::Number(Number::from(n)))
                            .ok_or_else(|| "integer overflow".to_string());
                    }
                }
                let fb = nb.as_f64().ok_or_else(|| "invalid divisor".to_string())?;
                if fb == 0.0 {
                    return Err("division by zero".to_string());
                }
                let fa = na.as_f64().ok_or_else(|| "invalid dividend".to_string())?;
                num_f64(fa / fb)
            }
            _ => Err("'/' requires numbers".to_string()),
        },
        BinaryOp::Or | BinaryOp::And => unreachable!(),
    }
}
