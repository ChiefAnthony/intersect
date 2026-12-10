//! Pure-Rust symbolic/numeric math expression evaluator with bounded parsing depth
//! and multi-point tolerance verification.

use std::collections::BTreeMap;

use intersect_domain::{SandboxExerciseArtifact, SandboxLanguage, SandboxRunResult};
use serde::Deserialize;

use crate::{BoxFuture, Evaluator, ExecError, ExecutionLimits};

const MAX_EXPR_LEN: usize = 4096;
const MAX_PARSE_DEPTH: usize = 64;

#[derive(Debug, Deserialize)]
struct MathTestSpec {
    expected: String,
    #[serde(default)]
    variables: Vec<String>,
    #[serde(default = "default_tolerance")]
    tolerance: f64,
    #[serde(default)]
    cases: Vec<BTreeMap<String, f64>>,
}

fn default_tolerance() -> f64 {
    1e-6
}

#[derive(Debug, Default)]
pub struct MathEvaluator;

impl MathEvaluator {
    pub fn new() -> Self {
        Self
    }
}

impl Evaluator for MathEvaluator {
    fn language(&self) -> SandboxLanguage {
        SandboxLanguage::Math
    }

    fn evaluate<'a>(
        &'a self,
        artifact: &'a SandboxExerciseArtifact,
        submitted: &'a str,
        _limits: &'a ExecutionLimits,
    ) -> BoxFuture<'a, Result<SandboxRunResult, ExecError>> {
        Box::pin(async move {
            let spec: MathTestSpec = serde_json::from_str(&artifact.test_code).map_err(|e| {
                ExecError::InvalidTestSpec(format!("invalid math test_code JSON: {e}"))
            })?;
            Ok(evaluate_math(&spec, submitted))
        })
    }
}

fn evaluate_math(spec: &MathTestSpec, submitted: &str) -> SandboxRunResult {
    let expected_rhs = strip_lhs(&spec.expected);
    let submitted_rhs = strip_lhs(submitted);

    let expected_ast = match parse_expr(expected_rhs) {
        Ok(ast) => ast,
        Err(err) => {
            return SandboxRunResult {
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                stdout: String::new(),
                stderr: format!("invalid expected expression: {err}"),
                summary: format!("FAIL: invalid expected expression: {err}"),
            };
        }
    };

    let submitted_ast = match parse_expr(submitted_rhs) {
        Ok(ast) => ast,
        Err(err) => {
            return SandboxRunResult {
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                stdout: String::new(),
                stderr: format!("parse error: {err}"),
                summary: format!("FAIL: could not parse math expression: {err}"),
            };
        }
    };

    let cases = if !spec.cases.is_empty() {
        spec.cases.clone()
    } else if spec.variables.is_empty() {
        vec![BTreeMap::new()]
    } else {
        default_sample_cases(&spec.variables)
    };

    let tol = spec.tolerance.abs().max(1e-12);
    let mut evaluated = 0usize;
    let mut failures = Vec::new();

    for env in &cases {
        let exp_val = match eval_ast(&expected_ast, env) {
            Ok(v) if v.is_finite() => v,
            _ => continue,
        };
        evaluated += 1;
        match eval_ast(&submitted_ast, env) {
            Ok(got_val) if got_val.is_finite() => {
                let abs_err = (got_val - exp_val).abs();
                let rel_scale = exp_val.abs().max(1.0);
                if abs_err > tol * rel_scale {
                    failures.push(format!(
                        "at {:?}: expected {:.6}, got {:.6} (diff {:.3e})",
                        env, exp_val, got_val, abs_err
                    ));
                }
            }
            Ok(non_finite) => {
                failures.push(format!(
                    "at {:?}: expected {:.6}, got {}",
                    env, exp_val, non_finite
                ));
            }
            Err(err) => {
                failures.push(format!("at {:?}: evaluation error: {err}", env));
            }
        }
    }

    if evaluated == 0 {
        return SandboxRunResult {
            passed: false,
            exit_code: Some(1),
            timed_out: false,
            stdout: String::new(),
            stderr: "no finite test cases could be evaluated".into(),
            summary: "FAIL: no finite test cases could be evaluated".into(),
        };
    }

    if failures.is_empty() {
        SandboxRunResult {
            passed: true,
            exit_code: Some(0),
            timed_out: false,
            stdout: format!("matched all {evaluated} test point(s) within tolerance {tol:.1e}"),
            stderr: String::new(),
            summary: format!("PASS: matched all {evaluated} evaluation point(s)."),
        }
    } else {
        let joined = failures.join("\n");
        SandboxRunResult {
            passed: false,
            exit_code: Some(1),
            timed_out: false,
            stdout: String::new(),
            stderr: joined.clone(),
            summary: format!(
                "FAIL: {} of {evaluated} point(s) mismatched.\n{}",
                failures.len(),
                failures[0]
            ),
        }
    }
}

fn default_sample_cases(vars: &[String]) -> Vec<BTreeMap<String, f64>> {
    const SAMPLES: [f64; 8] = [-3.7, -1.3, -0.5, 0.25, 0.75, 1.5, 2.7, 5.2];
    SAMPLES
        .iter()
        .enumerate()
        .map(|(row, &base)| {
            vars.iter()
                .enumerate()
                .map(|(col, v)| {
                    let shifted = SAMPLES[(row + col * 3) % SAMPLES.len()] + (col as f64) * 0.13;
                    (v.clone(), if col == 0 { base } else { shifted })
                })
                .collect()
        })
        .collect()
}

/// Strips a leading assignment like `y = 2*x + 1` or `f(x) = x^2` when present.
fn strip_lhs(input: &str) -> &str {
    let trimmed = input.trim();
    if let Some((lhs, rhs)) = trimmed.split_once('=')
        && !lhs.contains('=')
        && !rhs.contains('=')
    {
        let lhs_t = lhs.trim();
        let valid_lhs = !lhs_t.is_empty()
            && lhs_t
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')' | ',' | ' '));
        if valid_lhs {
            return rhs.trim();
        }
    }
    trimmed
}

#[derive(Debug, Clone)]
enum Expr {
    Num(f64),
    Var(String),
    Neg(Box<Expr>),
    Bin {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Call {
        name: String,
        args: Vec<Expr>,
    },
}

#[derive(Debug, Clone, Copy)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Caret,
    LParen,
    RParen,
    Comma,
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    if input.len() > MAX_EXPR_LEN {
        return Err(format!("expression exceeds {MAX_EXPR_LEN} bytes"));
    }
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        match b {
            b'+' => {
                tokens.push(Token::Plus);
                i += 1;
            }
            b'-' => {
                tokens.push(Token::Minus);
                i += 1;
            }
            b'*' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    tokens.push(Token::Caret);
                    i += 2;
                } else {
                    tokens.push(Token::Star);
                    i += 1;
                }
            }
            b'/' => {
                tokens.push(Token::Slash);
                i += 1;
            }
            b'^' => {
                tokens.push(Token::Caret);
                i += 1;
            }
            b'(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            b',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            b'0'..=b'9' | b'.' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
                    let exp_start = i;
                    i += 1;
                    if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
                        i += 1;
                    }
                    let digits_start = i;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == digits_start {
                        i = exp_start;
                    }
                }
                let raw = &input[start..i];
                let num: f64 = raw.parse().map_err(|_| format!("invalid number `{raw}`"))?;
                tokens.push(Token::Num(num));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                tokens.push(Token::Ident(input[start..i].to_owned()));
            }
            _ => {
                return Err(format!(
                    "unexpected character `{}`",
                    input[i..].chars().next().unwrap_or('?')
                ));
            }
        }
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

fn parse_expr(input: &str) -> Result<Expr, String> {
    let tokens = tokenize(input)?;
    if tokens.is_empty() {
        return Err("empty expression".into());
    }
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    let expr = parser.parse_add()?;
    if parser.pos < parser.tokens.len() {
        return Err(format!(
            "unexpected trailing token `{:?}`",
            parser.tokens[parser.pos]
        ));
    }
    Ok(expr)
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn enter(&mut self) -> Result<(), String> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err("expression nesting depth exceeded".into());
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        self.enter()?;
        let mut lhs = self.parse_mul()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Token::Plus => BinOp::Add,
                Token::Minus => BinOp::Sub,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_mul()?;
            lhs = Expr::Bin {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        self.leave();
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Expr, String> {
        self.enter()?;
        let mut lhs = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            match tok {
                Token::Star => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = Expr::Bin {
                        op: BinOp::Mul,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    };
                }
                Token::Slash => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    lhs = Expr::Bin {
                        op: BinOp::Div,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    };
                }
                // Implicit multiplication: `2x`, `2(x+1)`, `(x+1)(x-1)`.
                Token::Ident(_) | Token::LParen => {
                    let rhs = self.parse_unary()?;
                    lhs = Expr::Bin {
                        op: BinOp::Mul,
                        lhs: Box::new(lhs),
                        rhs: Box::new(rhs),
                    };
                }
                _ => break,
            }
        }
        self.leave();
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        self.enter()?;
        let res = match self.peek() {
            Some(Token::Plus) => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(Token::Minus) => {
                self.pos += 1;
                Ok(Expr::Neg(Box::new(self.parse_unary()?)))
            }
            _ => self.parse_pow(),
        };
        self.leave();
        res
    }

    fn parse_pow(&mut self) -> Result<Expr, String> {
        self.enter()?;
        let base = self.parse_primary()?;
        let res = if matches!(self.peek(), Some(Token::Caret)) {
            self.pos += 1;
            let exp = self.parse_unary()?;
            Ok(Expr::Bin {
                op: BinOp::Pow,
                lhs: Box::new(base),
                rhs: Box::new(exp),
            })
        } else {
            Ok(base)
        };
        self.leave();
        res
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        let tok = self
            .peek()
            .cloned()
            .ok_or_else(|| "unexpected end of expression".to_owned())?;
        match tok {
            Token::Num(n) => {
                self.pos += 1;
                Ok(Expr::Num(n))
            }
            Token::Ident(name) => {
                self.pos += 1;
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            args.push(self.parse_add()?);
                            if matches!(self.peek(), Some(Token::Comma)) {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                    }
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        return Err(format!("missing `)` in call to `{name}`"));
                    }
                    self.pos += 1;
                    Ok(Expr::Call { name, args })
                } else {
                    Ok(Expr::Var(name))
                }
            }
            Token::LParen => {
                self.pos += 1;
                let inner = self.parse_add()?;
                if !matches!(self.peek(), Some(Token::RParen)) {
                    return Err("missing closing `)`".into());
                }
                self.pos += 1;
                Ok(inner)
            }
            other => Err(format!("unexpected token `{other:?}`")),
        }
    }
}

fn eval_ast(expr: &Expr, env: &BTreeMap<String, f64>) -> Result<f64, String> {
    match expr {
        Expr::Num(n) => Ok(*n),
        Expr::Var(name) => {
            if let Some(&v) = env.get(name) {
                return Ok(v);
            }
            match name.to_ascii_lowercase().as_str() {
                "pi" => Ok(std::f64::consts::PI),
                "e" => Ok(std::f64::consts::E),
                _ => Err(format!("unknown variable `{name}`")),
            }
        }
        Expr::Neg(inner) => Ok(-eval_ast(inner, env)?),
        Expr::Bin { op, lhs, rhs } => {
            let a = eval_ast(lhs, env)?;
            let b = eval_ast(rhs, env)?;
            Ok(match op {
                BinOp::Add => a + b,
                BinOp::Sub => a - b,
                BinOp::Mul => a * b,
                BinOp::Div => a / b,
                BinOp::Pow => a.powf(b),
            })
        }
        Expr::Call { name, args } => {
            let vals: Vec<f64> = args
                .iter()
                .map(|a| eval_ast(a, env))
                .collect::<Result<_, _>>()?;
            let one = |f: fn(f64) -> f64| -> Result<f64, String> {
                if vals.len() != 1 {
                    return Err(format!("`{name}` expects 1 argument, got {}", vals.len()));
                }
                Ok(f(vals[0]))
            };
            let two = |f: fn(f64, f64) -> f64| -> Result<f64, String> {
                if vals.len() != 2 {
                    return Err(format!("`{name}` expects 2 arguments, got {}", vals.len()));
                }
                Ok(f(vals[0], vals[1]))
            };
            match name.to_ascii_lowercase().as_str() {
                "sin" => one(f64::sin),
                "cos" => one(f64::cos),
                "tan" => one(f64::tan),
                "asin" => one(f64::asin),
                "acos" => one(f64::acos),
                "atan" => one(f64::atan),
                "sinh" => one(f64::sinh),
                "cosh" => one(f64::cosh),
                "tanh" => one(f64::tanh),
                "exp" => one(f64::exp),
                "ln" => one(f64::ln),
                "log" => {
                    if vals.len() == 1 {
                        Ok(vals[0].ln())
                    } else if vals.len() == 2 {
                        Ok(vals[0].log(vals[1]))
                    } else {
                        Err("`log` expects 1 or 2 arguments".into())
                    }
                }
                "log10" => one(f64::log10),
                "log2" => one(f64::log2),
                "sqrt" => one(f64::sqrt),
                "abs" => one(f64::abs),
                "floor" => one(f64::floor),
                "ceil" => one(f64::ceil),
                "pow" => two(f64::powf),
                "min" => two(f64::min),
                "max" => two(f64::max),
                _ => Err(format!("unknown function `{name}`")),
            }
        }
    }
}
