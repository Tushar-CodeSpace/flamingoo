//! Safe deterministic expression evaluator and `${{ ... }}` template renderer.

use std::collections::BTreeMap;

use crate::error::CoreError;
use crate::state::JobRunState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExprStatus {
    Success,
    /// Both `JobRunState::Failed` and `JobRunState::TimedOut` map to `Failure`.
    Failure,
    Cancelled,
}

impl ExprStatus {
    /// Aggregates upstream job states into an `ExprStatus`.
    pub fn from_job_states(states: &[JobRunState]) -> Self {
        if states.contains(&JobRunState::Cancelled) {
            Self::Cancelled
        } else if states.contains(&JobRunState::Failed) || states.contains(&JobRunState::TimedOut) {
            Self::Failure
        } else {
            Self::Success
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExprContext {
    pub status: ExprStatus,
    pub env: BTreeMap<String, String>,
    pub inputs: BTreeMap<String, String>,
    pub steps: BTreeMap<String, BTreeMap<String, String>>,
    pub needs: BTreeMap<String, BTreeMap<String, String>>,
    pub trigger_type: String,
    pub trigger_ref_name: String,
}

impl ExprContext {
    /// Renders `trigger.ref_name` with `"default"` fallback for concurrency groups.
    pub fn concurrency_ref_name(&self) -> &str {
        if self.trigger_ref_name.is_empty() {
            "default"
        } else {
            self.trigger_ref_name.as_str()
        }
    }
}

/// Evaluates a boolean condition expression (`if:` clause) with no arbitrary code execution.
pub fn evaluate_expression(expr: &str, ctx: &ExprContext) -> Result<bool, CoreError> {
    let tokens = tokenize(expr)?;
    if tokens.is_empty() {
        return Err(CoreError::validation("expression cannot be empty"));
    }
    let mut parser = ExprParser {
        tokens: &tokens,
        pos: 0,
        ctx,
    };
    let val = parser.parse_or()?;
    if parser.pos != parser.tokens.len() {
        return Err(CoreError::validation(format!(
            "unexpected token at end of expression: '{expr}'"
        )));
    }
    Ok(val.as_bool())
}

/// Renders `${{ key }}` placeholders for safe keys (`trigger.ref_name`, `trigger.type`,
/// `inputs.<NAME>`, `env.<NAME>`). Unknown keys resolve to empty string.
pub fn render_template(template: &str, ctx: &ExprContext, default_empty_ref: bool) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 3..];
        if let Some(end) = after.find("}}") {
            let key = after[..end].trim();
            let resolved = resolve_reference(key, ctx, default_empty_ref);
            out.push_str(&resolved);
            rest = &after[end + 2..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn resolve_reference(key: &str, ctx: &ExprContext, default_empty_ref: bool) -> String {
    match key {
        "trigger.type" => ctx.trigger_type.clone(),
        "trigger.ref_name" => {
            if default_empty_ref && ctx.trigger_ref_name.is_empty() {
                "default".to_string()
            } else {
                ctx.trigger_ref_name.clone()
            }
        }
        other => {
            if let Some(name) = other.strip_prefix("env.") {
                ctx.env.get(name).cloned().unwrap_or_default()
            } else if let Some(name) = other.strip_prefix("inputs.") {
                ctx.inputs.get(name).cloned().unwrap_or_default()
            } else if let Some(rest) = other.strip_prefix("steps.") {
                resolve_nested_output(&ctx.steps, rest)
            } else if let Some(rest) = other.strip_prefix("needs.") {
                resolve_nested_output(&ctx.needs, rest)
            } else {
                String::new()
            }
        }
    }
}

fn resolve_nested_output(map: &BTreeMap<String, BTreeMap<String, String>>, rest: &str) -> String {
    let Some((entity_id, after)) = rest.split_once(".outputs.") else {
        return String::new();
    };
    map.get(entity_id)
        .and_then(|outputs| outputs.get(after))
        .cloned()
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Ident(String),
    Str(String),
    LParen,
    RParen,
    EqEq,
    NotEq,
    AndAnd,
    OrOr,
    Bang,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Bool(bool),
    Str(String),
}

impl Value {
    fn as_bool(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Str(s) => !s.is_empty(),
        }
    }

    fn as_string(&self) -> String {
        match self {
            Self::Bool(b) => b.to_string(),
            Self::Str(s) => s.clone(),
        }
    }
}

fn tokenize(input: &str) -> Result<Vec<Token>, CoreError> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '=' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(Token::EqEq);
                i += 2;
            }
            '!' if chars.get(i + 1) == Some(&'=') => {
                tokens.push(Token::NotEq);
                i += 2;
            }
            '!' => {
                tokens.push(Token::Bang);
                i += 1;
            }
            '&' if chars.get(i + 1) == Some(&'&') => {
                tokens.push(Token::AndAnd);
                i += 2;
            }
            '|' if chars.get(i + 1) == Some(&'|') => {
                tokens.push(Token::OrOr);
                i += 2;
            }
            '\'' | '"' => {
                let quote = ch;
                i += 1;
                let mut buf = String::new();
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == quote {
                        i += 1;
                        closed = true;
                        break;
                    }
                    buf.push(chars[i]);
                    i += 1;
                }
                if !closed {
                    return Err(CoreError::validation("unterminated string in expression"));
                }
                tokens.push(Token::Str(buf));
            }
            c if c.is_ascii_alphanumeric() || c == '_' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric()
                        || chars[i] == '_'
                        || chars[i] == '.'
                        || chars[i] == '-')
                {
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                tokens.push(Token::Ident(ident));
            }
            other => {
                return Err(CoreError::validation(format!(
                    "unexpected character '{other}' in expression"
                )));
            }
        }
    }
    Ok(tokens)
}

struct ExprParser<'a> {
    tokens: &'a [Token],
    pos: usize,
    ctx: &'a ExprContext,
}

impl<'a> ExprParser<'a> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos).cloned();
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn parse_or(&mut self) -> Result<Value, CoreError> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(Token::OrOr)) {
            self.next();
            let right = self.parse_and()?;
            left = Value::Bool(left.as_bool() || right.as_bool());
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Value, CoreError> {
        let mut left = self.parse_equality()?;
        while matches!(self.peek(), Some(Token::AndAnd)) {
            self.next();
            let right = self.parse_equality()?;
            left = Value::Bool(left.as_bool() && right.as_bool());
        }
        Ok(left)
    }

    fn parse_equality(&mut self) -> Result<Value, CoreError> {
        let mut left = self.parse_unary()?;
        loop {
            match self.peek() {
                Some(Token::EqEq) => {
                    self.next();
                    let right = self.parse_unary()?;
                    left = Value::Bool(left.as_string() == right.as_string());
                }
                Some(Token::NotEq) => {
                    self.next();
                    let right = self.parse_unary()?;
                    left = Value::Bool(left.as_string() != right.as_string());
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Value, CoreError> {
        if matches!(self.peek(), Some(Token::Bang)) {
            self.next();
            let val = self.parse_unary()?;
            return Ok(Value::Bool(!val.as_bool()));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Value, CoreError> {
        match self.next() {
            Some(Token::Str(s)) => Ok(Value::Str(s)),
            Some(Token::LParen) => {
                let inner = self.parse_or()?;
                match self.next() {
                    Some(Token::RParen) => Ok(inner),
                    _ => Err(CoreError::validation("missing closing ')' in expression")),
                }
            }
            Some(Token::Ident(ident)) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.next();
                    match self.next() {
                        Some(Token::RParen) => {}
                        _ => {
                            return Err(CoreError::validation(format!(
                                "function '{ident}' accepts zero arguments"
                            )));
                        }
                    }
                    let result = match ident.as_str() {
                        "success" => self.ctx.status == ExprStatus::Success,
                        "failure" => self.ctx.status == ExprStatus::Failure,
                        "cancelled" => self.ctx.status == ExprStatus::Cancelled,
                        "always" => true,
                        other => {
                            return Err(CoreError::validation(format!(
                                "unknown expression function '{other}'"
                            )));
                        }
                    };
                    Ok(Value::Bool(result))
                } else {
                    match ident.as_str() {
                        "true" => Ok(Value::Bool(true)),
                        "false" => Ok(Value::Bool(false)),
                        other => Ok(Value::Str(resolve_reference(other, self.ctx, false))),
                    }
                }
            }
            Some(tok) => Err(CoreError::validation(format!(
                "unexpected token {tok:?} in expression"
            ))),
            None => Err(CoreError::validation("unexpected end of expression")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_ctx(status: ExprStatus) -> ExprContext {
        let mut env = BTreeMap::new();
        env.insert("APP_ENV".to_string(), "ci".to_string());
        let mut inputs = BTreeMap::new();
        inputs.insert("channel".to_string(), "staging".to_string());
        ExprContext {
            status,
            env,
            inputs,
            steps: BTreeMap::new(),
            needs: BTreeMap::new(),
            trigger_type: "push".to_string(),
            trigger_ref_name: "refs/heads/main".to_string(),
        }
    }

    #[test]
    fn evaluates_status_and_boolean_precedence() {
        let ok_ctx = sample_ctx(ExprStatus::Success);
        let fail_ctx = sample_ctx(ExprStatus::Failure);
        let cancel_ctx = sample_ctx(ExprStatus::Cancelled);

        assert!(evaluate_expression("success()", &ok_ctx).unwrap());
        assert!(!evaluate_expression("failure()", &ok_ctx).unwrap());
        assert!(evaluate_expression("failure() || always()", &ok_ctx).unwrap());
        assert!(evaluate_expression("failure()", &fail_ctx).unwrap());
        assert!(evaluate_expression("cancelled()", &cancel_ctx).unwrap());
        assert!(evaluate_expression(
            "success() && env.APP_ENV == 'ci' && inputs.channel != 'prod'",
            &ok_ctx
        )
        .unwrap());
        assert!(!evaluate_expression("!(success())", &ok_ctx).unwrap());
    }

    #[test]
    fn timed_out_maps_to_failure_status() {
        assert_eq!(
            ExprStatus::from_job_states(&[JobRunState::Succeeded, JobRunState::TimedOut]),
            ExprStatus::Failure
        );
    }

    #[test]
    fn renders_templates_with_default_empty_ref() {
        let mut ctx = sample_ctx(ExprStatus::Success);
        ctx.trigger_ref_name = String::new();
        assert_eq!(
            render_template("svc-${{ trigger.ref_name }}", &ctx, true),
            "svc-default"
        );
        assert_eq!(
            render_template("svc-${{ trigger.ref_name }}", &ctx, false),
            "svc-"
        );
    }

    #[test]
    fn rejects_malformed_expressions_without_panicking() {
        let ctx = sample_ctx(ExprStatus::Success);
        assert!(evaluate_expression("", &ctx).is_err());
        assert!(evaluate_expression("unknown_fn()", &ctx).is_err());
        assert!(evaluate_expression("success( &&", &ctx).is_err());
        assert!(evaluate_expression("env.FOO == 'unterminated", &ctx).is_err());
    }
}
