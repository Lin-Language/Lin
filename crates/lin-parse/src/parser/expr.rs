use lin_common::{Diagnostic, Span};
use lin_lex::TokenKind;
use crate::ast::*;
use super::layout::ClosedIf;
use super::Parser;

/// True when `LIN_FMT_ALLOW_TRAILING_COMMA` is set — an escape hatch so `lin fmt` can parse
/// legacy files that still contain literal trailing commas and rewrite them away. Normal
/// compilation leaves it unset, so trailing commas in array/object literals stay an error.
fn allow_trailing_comma() -> bool {
    std::env::var_os("LIN_FMT_ALLOW_TRAILING_COMMA").is_some()
}

fn op_text(op: &BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::Eq => "==",
        BinOp::NotEq => "!=",
        BinOp::Lt => "<",
        BinOp::LtEq => "<=",
        BinOp::Gt => ">",
        BinOp::GtEq => ">=",
        BinOp::And => "&&",
        BinOp::Or => "||",
        BinOp::BAnd => "&",
        BinOp::BOr => "|",
        BinOp::BXor => "^",
        BinOp::Shl => "<<",
        BinOp::Shr => ">>",
    }
}

impl Parser {
    pub(crate) fn parse_expr(&mut self) -> Expr {
        self.parse_coalesce_expr()
    }

    /// Null-coalescing `left ?? right` — the LOWEST binary rung (rung 13, below `||`; ADR-005).
    /// Left-associative, short-circuiting (semantics fixed in lin-check/lowering: `left` once,
    /// `right` only when `left` is Null). To match JS, an UNPARENTHESISED mix of `??` directly with
    /// `&&`/`||` is a parse error in BOTH directions (`a || b ?? c` and `a ?? b || c`) — wrap the
    /// logical sub-expression in parens. Continuation lines mirror `||`/`&&` (ADR-001).
    pub(crate) fn parse_coalesce_expr(&mut self) -> Expr {
        // Transient signal: did the operand we are about to parse consume a TOP-LEVEL `||`/`&&`?
        // We reset before each operand and read it right after, so a parenthesised group (which is
        // parsed by a NESTED parse_coalesce_expr that restores the flag on exit) does not leak.
        let saved_logical = self.produced_unparenthesized_logical;
        self.produced_unparenthesized_logical = false;
        let mut left = self.parse_or_expr();
        let mut left_was_logical = self.produced_unparenthesized_logical;

        // No `??` follows: nothing to coalesce, nothing to check. Restore the caller's flag (so a
        // parenthesised `(a || b)` does not leak a top-level-logical signal upward) and return.
        self.skip_continuation_newline(TokenKind::QuestionQuestion);
        if !self.check(TokenKind::QuestionQuestion) {
            self.produced_unparenthesized_logical = saved_logical;
            return left;
        }

        loop {
            self.skip_continuation_newline(TokenKind::QuestionQuestion);
            if !self.check(TokenKind::QuestionQuestion) { break; }
            let span = self.current_span();
            // `a || b ?? c` / `a && b ?? c`: the left operand mixed `??` with `||`/`&&` unparen'd.
            if left_was_logical {
                self.error_mixed_coalesce(span);
            }
            self.advance();
            self.produced_unparenthesized_logical = false;
            let right = self.parse_operand("??", span, Self::parse_or_expr);
            // `a ?? b || c` / `a ?? b && c`: the right operand mixed unparenthesised.
            if self.produced_unparenthesized_logical {
                self.error_mixed_coalesce(span);
            }
            left = Expr::Coalesce {
                left: Box::new(left),
                right: Box::new(right),
                span,
            };
            // The Coalesce node itself is not a `||`/`&&`, and we have already validated the chain,
            // so subsequent `??` rungs see a non-logical left.
            left_was_logical = false;
        }
        self.produced_unparenthesized_logical = saved_logical;
        left
    }

    /// The right-hand side of the binary operator `op`, with the cursor just past it. Outside
    /// `()`/`[]`/`{}` (where no layout tokens exist) it must start on the operator's line.
    fn parse_operand(&mut self, op: &str, op_span: Span, operand: fn(&mut Self) -> Expr) -> Expr {
        if !matches!(
            self.tokens.get(self.pos).map(|t| &t.kind),
            None | Some(TokenKind::Indent | TokenKind::Dedent | TokenKind::Newline | TokenKind::Eof)
        ) {
            return operand(self);
        }
        if matches!(self.tokens.get(self.pos).map(|t| &t.kind), None | Some(TokenKind::Eof)) {
            self.diagnostics.push(Diagnostic::error(op_span, format!("something is missing after `{op}`")));
            return Expr::NullLit(op_span);
        }
        let help = if op == "&&" || op == "||" {
            format!("put the right-hand side on the same line, or begin the next line with `{op}`")
        } else {
            "put the right-hand side on the same line".to_string()
        };
        self.diagnostics.push(
            Diagnostic::error(op_span, format!("`{op}` ends the line, so it has no right-hand side"))
                .with_help(help),
        );
        // Still consume an operand on a following line, so that it raises no further errors.
        self.skip_newlines();
        match self.tokens.get(self.pos).map(|t| &t.kind) {
            None | Some(TokenKind::Dedent | TokenKind::Eof) => Expr::NullLit(op_span),
            Some(TokenKind::Indent) => self.parse_block(),
            _ => operand(self),
        }
    }

    /// A line or the file ends where an expression or pattern is required.
    pub(super) fn error_missing_expression(&mut self) {
        if self.diagnostics.len() > self.error_count_at_stmt_start {
            return;
        }
        let last = self.tokens[..self.pos]
            .iter()
            .rev()
            .find(|t| !matches!(t.kind, TokenKind::Indent | TokenKind::Dedent | TokenKind::Newline));
        let span = last.map_or_else(|| self.current_span(), |t| t.span);
        self.diagnostics.push(
            Diagnostic::error(span, "something is missing after this")
                .with_help("put it on the same line"),
        );
    }

    fn error_mixed_coalesce(&mut self, span: lin_common::Span) {
        self.diagnostics.push(
            Diagnostic::error(span, "cannot mix `||`/`&&` and `??` without parentheses")
                .with_help(
                    "wrap the `||`/`&&` sub-expression in parentheses, e.g. `(a || b) ?? c` or `a ?? (b || c)`",
                ),
        );
    }

    pub(crate) fn parse_expr_or_block(&mut self) -> Expr {
        if self.check(TokenKind::Indent) {
            self.parse_block()
        } else {
            self.parse_expr()
        }
    }

    pub(crate) fn parse_block(&mut self) -> Expr {
        let span = self.current_span();
        self.advance(); // consume Indent
        let mut stmts = Vec::new();
        let mut last_expr: Option<Expr> = None;
        let mut block_column = None;

        loop {
            self.skip_newlines();
            self.reject_indent();
            if self.check(TokenKind::Dedent) || self.is_at_end() {
                break;
            }
            match block_column {
                Some(column) => self.check_statement_column(column),
                None => block_column = Some(self.current_column()),
            }

            // Try to parse a statement
            match self.peek_kind() {
                TokenKind::Val => {
                    if let Some(e) = last_expr.take() {
                        stmts.push(Stmt::Expr(e));
                    }
                    stmts.push(self.parse_val(false));
                }
                TokenKind::Var => {
                    if let Some(e) = last_expr.take() {
                        stmts.push(Stmt::Expr(e));
                    }
                    stmts.push(self.parse_var(false));
                }
                _ => {
                    if let Some(e) = last_expr.take() {
                        stmts.push(Stmt::Expr(e));
                    }
                    last_expr = Some(self.parse_expr());
                }
            }
        }

        if self.check(TokenKind::Dedent) {
            self.advance();
        }

        let final_expr = last_expr.unwrap_or(Expr::NullLit(span));
        if stmts.is_empty() {
            final_expr
        } else {
            // Full extent: opening Indent .. end of the tail expr (the last thing in the block).
            let full_span = span.to(final_expr.full_span());
            Expr::Block(stmts, Box::new(final_expr), span, full_span)
        }
    }

    pub(crate) fn parse_or_expr(&mut self) -> Expr {
        let mut left = self.parse_and_expr();
        loop {
            self.skip_continuation_newline(TokenKind::Or);
            if !self.check(TokenKind::Or) { break; }
            self.produced_unparenthesized_logical = true;
            let span = self.current_span();
            self.advance();
            let right = self.parse_operand("||", span, Self::parse_and_expr);
            left = Expr::BinaryOp {
                left: Box::new(left),
                op: BinOp::Or,
                right: Box::new(right),
                span,
            };
        }
        left
    }

    pub(crate) fn parse_and_expr(&mut self) -> Expr {
        let mut left = self.parse_bitor_expr();
        loop {
            self.skip_continuation_newline(TokenKind::And);
            if !self.check(TokenKind::And) { break; }
            self.produced_unparenthesized_logical = true;
            let span = self.current_span();
            self.advance();
            let right = self.parse_operand("&&", span, Self::parse_bitor_expr);
            left = Expr::BinaryOp {
                left: Box::new(left),
                op: BinOp::And,
                right: Box::new(right),
                span,
            };
        }
        left
    }

    // Bitwise OR `|` (value position only; type-expression `|` is parsed separately).
    pub(crate) fn parse_bitor_expr(&mut self) -> Expr {
        let mut left = self.parse_bitxor_expr();
        loop {
            self.skip_continuation_newline(TokenKind::Pipe);
            if !self.check(TokenKind::Pipe) { break; }
            let span = self.current_span();
            self.advance();
            let right = self.parse_operand("|", span, Self::parse_bitxor_expr);
            left = Expr::BinaryOp {
                left: Box::new(left),
                op: BinOp::BOr,
                right: Box::new(right),
                span,
            };
        }
        left
    }

    // Bitwise XOR `^`.
    pub(crate) fn parse_bitxor_expr(&mut self) -> Expr {
        let mut left = self.parse_bitand_expr();
        loop {
            self.skip_continuation_newline(TokenKind::Caret);
            if !self.check(TokenKind::Caret) { break; }
            let span = self.current_span();
            self.advance();
            let right = self.parse_operand("^", span, Self::parse_bitand_expr);
            left = Expr::BinaryOp {
                left: Box::new(left),
                op: BinOp::BXor,
                right: Box::new(right),
                span,
            };
        }
        left
    }

    // Bitwise AND `&`.
    pub(crate) fn parse_bitand_expr(&mut self) -> Expr {
        let mut left = self.parse_equality_expr();
        loop {
            self.skip_continuation_newline(TokenKind::Amp);
            if !self.check(TokenKind::Amp) { break; }
            let span = self.current_span();
            self.advance();
            let right = self.parse_operand("&", span, Self::parse_equality_expr);
            left = Expr::BinaryOp {
                left: Box::new(left),
                op: BinOp::BAnd,
                right: Box::new(right),
                span,
            };
        }
        left
    }

    pub(crate) fn parse_equality_expr(&mut self) -> Expr {
        let mut left = self.parse_comparison_expr();
        loop {
            let op = match self.peek_kind() {
                TokenKind::EqEq => BinOp::Eq,
                TokenKind::NotEq => BinOp::NotEq,
                // Bare `=` in expression context is almost always `==` — suggest the fix.
                TokenKind::Eq => {
                    let span = self.current_span();
                    self.diagnostics.push(
                        Diagnostic::error(span, "unexpected `=` in expression")
                            .with_help("did you mean `==` for equality comparison?")
                    );
                    self.advance();
                    self.skip_newlines();
                    let right = self.parse_comparison_expr();
                    left = Expr::BinaryOp { left: Box::new(left), op: BinOp::Eq, right: Box::new(right), span };
                    continue;
                }
                _ => break,
            };
            let span = self.current_span();
            self.advance();
            let right = self.parse_operand(op_text(&op), span, Self::parse_comparison_expr);
            left = Expr::BinaryOp { left: Box::new(left), op, right: Box::new(right), span };
        }
        left
    }

    pub(crate) fn parse_comparison_expr(&mut self) -> Expr {
        let mut left = self.parse_is_has_expr();
        loop {
            let op = match self.peek_kind() {
                TokenKind::Lt => BinOp::Lt,
                TokenKind::LtEq => BinOp::LtEq,
                TokenKind::Gt => BinOp::Gt,
                TokenKind::GtEq => BinOp::GtEq,
                _ => break,
            };
            let span = self.current_span();
            self.advance();
            let right = self.parse_operand(op_text(&op), span, Self::parse_shift_expr);
            left = Expr::BinaryOp { left: Box::new(left), op, right: Box::new(right), span };
        }
        left
    }

    pub(crate) fn parse_is_has_expr(&mut self) -> Expr {
        let left = self.parse_shift_expr();
        // Inside an inline match scrutinee (no Newline to bound it, ADR-001), a following
        // `is`/`has` begins the FIRST arm, not an infix type-test on the scrutinee — so skip it.
        if self.suppress_is_has {
            return left;
        }
        // Within an inline match arm body, an `is`/`has` at or left of the arm column is the
        // next arm's head, not an infix test on this body. (Inline tests like `x is Foo` sit at
        // a strictly greater column and are still consumed.)
        if self.check(TokenKind::Is) || self.check(TokenKind::Has) {
            if let Some(floor) = self.match_arm_floor {
                if self.current_column() <= floor {
                    return left;
                }
            }
        }
        if self.check(TokenKind::Is) {
            let span = self.current_span();
            self.advance();
            let pattern = self.parse_pattern();
            return Expr::Is { expr: Box::new(left), pattern: Box::new(pattern), span };
        }
        if self.check(TokenKind::Has) {
            let span = self.current_span();
            self.advance();
            let pattern = self.parse_pattern();
            return Expr::Has { expr: Box::new(left), pattern: Box::new(pattern), span };
        }
        left
    }

    // Bitwise shift `<<` `>>`. The lexer emits single `Lt`/`Gt` tokens so that nested
    // generic types (`Promise<Promise<Int32>>`) keep closing with `expect(Gt)`. We detect a
    // shift here, in value position only, by checking for two ADJACENT `Lt`/`Gt` tokens
    // (the first token's span.end == the second's span.start, same file). Type expressions
    // are parsed by a separate path, so generics are unaffected.
    pub(crate) fn parse_shift_expr(&mut self) -> Expr {
        let mut left = self.parse_additive_expr();
        loop {
            let op = if self.adjacent_pair(TokenKind::Lt, TokenKind::Lt) {
                BinOp::Shl
            } else if self.adjacent_pair(TokenKind::Gt, TokenKind::Gt) {
                BinOp::Shr
            } else {
                break;
            };
            let span = self.current_span();
            self.advance(); // first < or >
            self.advance(); // second < or >
            let right = self.parse_operand(op_text(&op), span, Self::parse_additive_expr);
            left = Expr::BinaryOp { left: Box::new(left), op, right: Box::new(right), span };
        }
        left
    }

    pub(crate) fn parse_additive_expr(&mut self) -> Expr {
        let mut left = self.parse_multiplicative_expr();
        loop {
            let op = match self.peek_kind() {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            let span = self.current_span();
            self.advance();
            let right = self.parse_operand(op_text(&op), span, Self::parse_multiplicative_expr);
            left = Expr::BinaryOp { left: Box::new(left), op, right: Box::new(right), span };
        }
        left
    }

    pub(crate) fn parse_multiplicative_expr(&mut self) -> Expr {
        let mut left = self.parse_unary_expr();
        loop {
            let op = match self.peek_kind() {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Mod,
                _ => break,
            };
            let span = self.current_span();
            self.advance();
            let right = self.parse_operand(op_text(&op), span, Self::parse_unary_expr);
            left = Expr::BinaryOp { left: Box::new(left), op, right: Box::new(right), span };
        }
        left
    }

    // Unary `~` (bitwise not) and `!` (logical not). Both bind tighter than `*`, looser
    // than postfix. Right-associative so `~~x` parses as `~(~x)` and `!!x` as `!(!x)`.
    pub(crate) fn parse_unary_expr(&mut self) -> Expr {
        if self.check(TokenKind::Tilde) {
            let span = self.current_span();
            self.advance();
            self.skip_newlines();
            let operand = self.parse_unary_expr();
            return Expr::UnaryOp {
                op: UnaryOp::BNot,
                operand: Box::new(operand),
                span,
            };
        }
        if self.check(TokenKind::Bang) {
            let span = self.current_span();
            self.advance();
            self.skip_newlines();
            let operand = self.parse_unary_expr();
            return Expr::UnaryOp {
                op: UnaryOp::Not,
                operand: Box::new(operand),
                span,
            };
        }
        self.parse_postfix_expr()
    }

    pub(crate) fn parse_postfix_expr(&mut self) -> Expr {
        let mut expr = self.parse_primary_expr();
        let mut after_block = self.prev_was_dedent();
        loop {
            match self.peek_kind() {
                // A `[`/`(` that opens a new source line is NOT a postfix index/call on the
                // previous expression — it starts a new statement (e.g. a line-leading array
                // literal returned from an inline lambda body). Inside `()`/`[]`/`{}` the line
                // break is invisible as a token (ADR-001), so we rely on `at_line_start`. This
                // mirrors the post-Dedent suppression for top-level blocks (ADR-001).
                // `T[]` — an expression followed by an EMPTY `[]` is never an index (an index
                // needs a key), so when the expression spells a type (`StopId`, `(A | B)`, `T[]`)
                // it is an array TYPE in expression position: the `fromJson` receiver form
                // `StopId[].fromJson(v)` / `fromJson(StopId[], v)`.
                TokenKind::LBracket
                    if !after_block && !self.at_line_start() && self.check_ahead(TokenKind::RBracket, 1) =>
                {
                    let Some(elem) = expr_as_type(&expr) else {
                        // Not a type: keep the old (index) path and its diagnostic.
                        let span = self.current_span();
                        let obj_start = expr.full_span();
                        self.advance(); // [
                        let key = self.parse_expr();
                        self.expect(TokenKind::RBracket);
                        let full_span = obj_start.to(self.prev_span());
                        expr = Expr::Index { object: Box::new(expr), key: Box::new(key), span, full_span };
                        continue;
                    };
                    // Both spans start at the element type, so a diagnostic on `(Nope | Int32)[]`
                    // points at the type rather than at its `|` operator.
                    let start = type_operand_extent(&expr);
                    let open = start;
                    self.advance(); // [
                    self.advance(); // ]
                    let full = start.to(self.prev_span());
                    expr = Expr::TypeRef(TypeExpr::Array(Box::new(elem), full), open, full);
                }
                TokenKind::LBracket if !after_block && !self.at_line_start() => {
                    let span = self.current_span();
                    let obj_start = expr.full_span();
                    self.advance(); // [
                    let key = self.parse_expr();
                    self.expect(TokenKind::RBracket);
                    if self.check(TokenKind::Eq) && !self.check_ahead(TokenKind::Eq, 1) {
                        self.advance(); // =
                        self.skip_newlines();
                        let value = self.parse_expr_or_block();
                        // object start .. end of the assigned value.
                        let full_span = obj_start.to(value.full_span());
                        expr = Expr::IndexAssign { object: Box::new(expr), key: Box::new(key), value: Box::new(value), span, full_span };
                        break;
                    }
                    // object start .. closing `]` (just consumed).
                    let full_span = obj_start.to(self.prev_span());
                    expr = Expr::Index { object: Box::new(expr), key: Box::new(key), span, full_span };
                }
                TokenKind::LParen if !after_block && !self.at_line_start() => {
                    let span = self.current_span();
                    let callee_start = expr.full_span();
                    self.advance(); // (
                    let (args, partial) = self.parse_call_args();
                    self.expect(TokenKind::RParen);
                    // callee start .. closing `)` (just consumed).
                    let full_span = callee_start.to(self.prev_span());
                    expr = Expr::Call { func: Box::new(expr), args, partial, span, full_span };
                }
                TokenKind::Ident(ref name)
                    if name == "?"
                        && !self.at_line_start()
                        && (self.check_ahead(TokenKind::Dot, 1) || self.check_ahead(TokenKind::LBracket, 1)) =>
                {
                    self.reject_optional_access();
                }
                TokenKind::Dot => {
                    after_block = false;
                    let span = self.current_span();
                    let recv_start = expr.full_span();
                    self.advance(); // .
                    self.skip_newlines();
                    let method_span = self.current_span();
                    let method = self.expect_ident();
                    let (args, partial) = if self.check(TokenKind::LParen) {
                        self.advance();
                        let (a, p) = self.parse_call_args();
                        self.expect(TokenKind::RParen);
                        (Some(a), p)
                    } else {
                        (None, false)
                    };
                    // receiver start .. closing `)` of the arg list, or the method ident when
                    // there is no parenthesised call (`x.foo`). Either way `prev_span` is the
                    // last token consumed for this dot-call.
                    let full_span = recv_start.to(self.prev_span());
                    expr = Expr::DotCall { receiver: Box::new(expr), method, method_span, args, partial, span, full_span };
                }
                TokenKind::Newline => {
                    // Look ahead past newlines/indent for dot-chaining
                    let saved = self.pos;
                    self.skip_newlines_and_indent();
                    if self.check(TokenKind::Dot) {
                        after_block = false;
                        continue; // The Dot case above will handle it
                    } else {
                        self.pos = saved;
                        break;
                    }
                }
                _ => break,
            }
        }
        expr
    }

    /// Report `?.` or `?[`, then skip to the access so that the rest of the expression parses.
    fn reject_optional_access(&mut self) {
        let dot = self.check_ahead(TokenKind::Dot, 1);
        let written = if dot { "?." } else { "?[" };
        let span = self.current_span().to(self.tokens[self.pos + 1].span);
        self.diagnostics.push(
            Diagnostic::error(span, format!("Lin has no `{written}`: bracket access is already null-safe")).with_help(
                "write `value[\"name\"]`, which is `null` when `value` is; before calling a function on the result, give it a default, as in `(value[\"name\"] ?? \"\").length()`",
            ),
        );
        self.advance(); // ?
        if dot && self.check_ahead(TokenKind::LBracket, 1) {
            self.advance(); // .
        }
    }

    /// Parses a call argument list. Returns the args and whether the list ended
    /// with an explicit trailing comma (`f(x,)`), which requests partial
    /// application rather than default-fill.
    pub(crate) fn parse_call_args(&mut self) -> (Vec<Expr>, bool) {
        let mut args = Vec::new();
        let mut trailing_comma = false;
        self.skip_newlines();
        if self.check(TokenKind::RParen) {
            return (args, false);
        }
        args.push(self.parse_arg_expr());
        while self.check(TokenKind::Comma) {
            self.advance();
            self.skip_newlines();
            if self.check(TokenKind::RParen) {
                trailing_comma = true;
                break;
            }
            args.push(self.parse_arg_expr());
        }
        self.skip_newlines();
        (args, trailing_comma)
    }

    pub(crate) fn parse_arg_expr(&mut self) -> Expr {
        self.skip_newlines();
        // An argument can be a function expression or a regular expression
        if self.is_function_start() || self.is_generic_function_start() {
            return self.parse_function_expr();
        }
        // Check for bare identifier lambda: name => body
        if self.is_bare_lambda() {
            return self.parse_bare_lambda();
        }
        self.parse_expr()
    }

    pub(crate) fn parse_primary_expr(&mut self) -> Expr {
        match self.peek_kind() {
            TokenKind::IntLit(..) => {
                let span = self.current_span();
                if let TokenKind::IntLit(v, suffix) = self.advance_kind() {
                    Expr::IntLit(v, suffix, span)
                } else {
                    unreachable!()
                }
            }
            TokenKind::FloatLit(..) => {
                let span = self.current_span();
                if let TokenKind::FloatLit(v, suffix) = self.advance_kind() {
                    Expr::FloatLit(v, suffix, span)
                } else {
                    unreachable!()
                }
            }
            TokenKind::StringLit(_) => {
                let span = self.current_span();
                if let TokenKind::StringLit(s) = self.advance_kind() {
                    Expr::StringLit(s, span)
                } else {
                    unreachable!()
                }
            }
            TokenKind::InterpString(_) => self.parse_interp_string(),
            TokenKind::True => {
                let span = self.current_span();
                self.advance();
                Expr::BoolLit(true, span)
            }
            TokenKind::False => {
                let span = self.current_span();
                self.advance();
                Expr::BoolLit(false, span)
            }
            TokenKind::Null => {
                let span = self.current_span();
                self.advance();
                Expr::NullLit(span)
            }
            TokenKind::Ident(_) => {
                let span = self.current_span();
                let name = self.expect_ident();
                // Check for assignment
                if self.check(TokenKind::Eq) && !self.check_ahead(TokenKind::Eq, 1) {
                    self.advance(); // =
                    self.skip_newlines();
                    let value = self.parse_expr_or_block();
                    return Expr::Assign { target: name, value: Box::new(value), span };
                }
                Expr::Ident(name, span)
            }
            // Delimited groups open a fresh balanced span; the `suppress_is_has` scrutinee guard
            // does not apply inside them, so `match (x is Foo) ...` parses its inner `is` test.
            TokenKind::LBrace => self.without_is_has_suppression(Self::parse_object_expr),
            TokenKind::LBracket => self.without_is_has_suppression(Self::parse_array_expr),
            TokenKind::LParen => self.without_is_has_suppression(Self::parse_paren_or_function),
            // Generic function literal `<T, ...>(...) => ...`. A primary expression never
            // otherwise begins with `<` (comparison `<` is only reached after a left operand).
            TokenKind::Lt if self.is_generic_function_start() => self.parse_function_expr(),
            TokenKind::If => self.parse_if_expr(),
            TokenKind::Match => self.parse_match_expr(),
            TokenKind::Return => {
                let span = self.current_span();
                let starts_line = self.newline_before_current();
                let column = self.current_column();
                self.advance();
                let has_value = !(self.is_at_end()
                    || self.check(TokenKind::Newline)
                    || self.check(TokenKind::Dedent)
                    || self.check(TokenKind::RParen)
                    || self.check(TokenKind::RBracket)
                    || self.check(TokenKind::RBrace)
                    || self.check(TokenKind::Comma)
                    || self.check(TokenKind::Else)
                    || self.check(TokenKind::When)
                    || self.newline_before_current());
                if !has_value && starts_line {
                    self.check_line_under_return(column);
                }
                let value = if has_value { Some(Box::new(self.parse_expr())) } else { None };
                Expr::Return(value, span)
            }
            TokenKind::Minus => {
                let span = self.current_span();
                self.advance();
                let right = self.parse_postfix_expr();
                Expr::UnaryOp { op: UnaryOp::Neg, operand: Box::new(right), span }
            }
            // Lin has no semicolons (spec §1.2). A `;` here is almost always someone
            // separating statements C-style (e.g. inside an inline closure body
            // `c => idx[c] = i; i = i + 1`). Emit an actionable diagnostic rather than the
            // misleading "Undefined variable ';'" that the old Ident-catch-all produced.
            TokenKind::Semicolon => {
                let span = self.current_span();
                self.diagnostics.push(
                    Diagnostic::error(
                        span,
                        "unexpected ';' — Lin has no semicolons",
                    )
                    .with_help("separate statements with newlines, not ';'"),
                );
                self.advance();
                Expr::NullLit(span)
            }
            TokenKind::InvalidString(msg) => {
                let span = self.current_span();
                self.diagnostics.push(Diagnostic::error(span, msg));
                self.advance();
                Expr::NullLit(span)
            }
            _ => {
                let span = self.current_span();
                let got = self.peek_kind();
                if matches!(got, TokenKind::Indent | TokenKind::Dedent | TokenKind::Newline) {
                    self.error_missing_expression();
                } else {
                    let message = match self.at_ignored_keyword() {
                        Some(word) => format!("`{word}` is a keyword and cannot be used as a name"),
                        None => format!("unexpected token {:?}", got),
                    };
                    let mut diagnostic = Diagnostic::error(span, message);
                    // `... => x => body`: a lambda without parentheses where it is not an argument.
                    if let (TokenKind::Arrow, Some(TokenKind::Ident(name))) =
                        (got, self.pos.checked_sub(1).map(|i| &self.tokens[i].kind))
                    {
                        diagnostic = diagnostic.with_help(format!(
                            "put the parameter in parentheses: `({name}) => ...`. `{name} => ...` is only read as a function when it is an argument of a call"
                        ));
                    }
                    self.diagnostics.push(diagnostic);
                }
                self.advance();
                Expr::NullLit(span)
            }
        }
    }

    pub(crate) fn parse_interp_string(&mut self) -> Expr {
        let span = self.current_span();
        let interp_parts = if let TokenKind::InterpString(parts) = self.advance_kind() {
            parts
        } else {
            unreachable!()
        };

        let mut string_parts = Vec::new();
        for part in interp_parts {
            match part {
                lin_lex::InterpPart::Literal(s) => {
                    string_parts.push(StringPart::Literal(s));
                }
                lin_lex::InterpPart::Expr(tokens) => {
                    let mut sub_parser = Parser::new(tokens);
                    sub_parser.source = self.source.clone();
                    let expr = sub_parser.parse_expr();
                    if sub_parser.diagnostics.is_empty() && !sub_parser.is_at_end() {
                        let span = sub_parser.current_span();
                        sub_parser.diagnostics.push(Diagnostic::error(
                            span,
                            "unexpected token in string interpolation: `${ ... }` holds exactly one expression".to_string(),
                        ));
                    }
                    // The sub-parser's diagnostics (a bad escape in a nested string, a malformed
                    // expression) must reach the caller; dropping them compiled the expression to `null`.
                    self.diagnostics.append(&mut sub_parser.diagnostics);
                    for warning in sub_parser.warnings {
                        if !self.warnings.iter().any(|w| w.span == warning.span) {
                            self.warnings.push(warning);
                        }
                    }
                    string_parts.push(StringPart::Expr(expr));
                }
            }
        }

        Expr::StringInterp(string_parts, span)
    }

    pub(crate) fn parse_object_expr(&mut self) -> Expr {
        let span = self.current_span();
        self.advance(); // {
        self.skip_newlines();
        let mut fields = Vec::new();
        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            let loop_start = self.pos;
            if self.check(TokenKind::DotDotDot) {
                self.advance();
                let expr = self.parse_expr();
                fields.push(ObjectField::Spread(expr));
            } else if let TokenKind::Ident(ref ident_name) = self.peek_kind() {
                if self.check_ahead(TokenKind::Colon, 1) {
                    // Unquoted key with colon: { name: ... } — error, must use quoted key.
                    let key_span = self.current_span();
                    let name = ident_name.clone();
                    self.diagnostics.push(
                        Diagnostic::error(key_span, "object keys must be quoted strings".to_string())
                            .with_help(format!("use a quoted key: \"{}\"", name))
                    );
                    let key = self.parse_expr();
                    self.expect(TokenKind::Colon);
                    self.skip_newlines();
                    let value = self.parse_expr();
                    fields.push(ObjectField::Pair(key, value));
                } else {
                    // Shorthand field: { name } → { "name": name }
                    let field_span = self.current_span();
                    let name = ident_name.clone();
                    self.advance();
                    fields.push(ObjectField::Pair(
                        Expr::StringLit(name.clone(), field_span),
                        Expr::Ident(name, field_span),
                    ));
                }
            } else {
                let key = self.parse_expr();
                self.expect(TokenKind::Colon);
                self.skip_newlines();
                let mut value = self.parse_expr();
                // `"f": x => body`: reported once, with the body taken as part of it.
                if matches!(value, Expr::Ident(..)) && self.check(TokenKind::Arrow) {
                    value = self.parse_primary_expr();
                    if !matches!(self.peek_kind(), TokenKind::Indent | TokenKind::Newline) {
                        self.parse_expr();
                    }
                }
                fields.push(ObjectField::Pair(key, value));
            }
            if self.check(TokenKind::Comma) {
                let comma_span = self.current_span();
                self.advance();
                self.skip_newlines();
                // A comma immediately before the closing `}` is a trailing comma, which is
                // not allowed in object literals (the formatter never emits one). Function
                // calls still accept `f(x,)` for partial application — that's parse_call_args.
                // LIN_FMT_ALLOW_TRAILING_COMMA lets `lin fmt` read legacy files that still
                // contain trailing commas so it can strip them; normal compilation rejects.
                if self.check(TokenKind::RBrace) && !allow_trailing_comma() {
                    self.diagnostics.push(Diagnostic::error(
                        comma_span,
                        "trailing comma is not allowed in object literals".to_string(),
                    ));
                }
            }
            self.skip_newlines();
            if self.ensure_progress(loop_start) {
                continue;
            }
        }
        self.expect(TokenKind::RBrace);
        // opening `{` .. closing `}` (just consumed).
        let full_span = span.to(self.prev_span());
        Expr::Object(fields, span, full_span)
    }

    pub(crate) fn parse_array_expr(&mut self) -> Expr {
        use crate::ast::ArrayElement;
        let span = self.current_span();
        self.advance(); // [
        self.skip_newlines();
        let mut elements = Vec::new();
        while !self.check(TokenKind::RBracket) && !self.is_at_end() {
            let loop_start = self.pos;
            if self.check(TokenKind::DotDotDot) {
                self.advance();
                let expr = self.parse_expr();
                elements.push(ArrayElement::Spread(expr));
            } else {
                elements.push(ArrayElement::Expr(self.parse_expr()));
            }
            if self.check(TokenKind::Comma) {
                let comma_span = self.current_span();
                self.advance();
                self.skip_newlines();
                // A comma immediately before the closing `]` is a trailing comma, which is
                // not allowed in array literals (the formatter never emits one).
                if self.check(TokenKind::RBracket) && !allow_trailing_comma() {
                    self.diagnostics.push(Diagnostic::error(
                        comma_span,
                        "trailing comma is not allowed in array literals".to_string(),
                    ));
                }
            }
            self.skip_newlines();
            if self.ensure_progress(loop_start) {
                continue;
            }
        }
        self.expect(TokenKind::RBracket);
        // opening `[` .. closing `]` (just consumed).
        let full_span = span.to(self.prev_span());
        Expr::Array(elements, span, full_span)
    }

    pub(crate) fn parse_if_expr(&mut self) -> Expr {
        // The offside floor for an inline (no-Indent) branch is the indentation of the LINE the
        // `if` sits on — not the `if` keyword's own column. When `if` starts its statement the
        // two coincide (unchanged behaviour); when `if` is a right-hand side
        // (`val x = if c then\n  A\nelse\n  B`) its wrapped branches indent relative to the
        // enclosing statement, which is left of the keyword, so anchoring on the keyword would
        // set an impossibly high floor and collapse the branch (orphaning the `else`). An
        // `else if` continuation reuses the SAME floor as the `if` it continues — see
        // `parse_if_expr_with_col`.
        let branch_col = self.line_start_column();
        self.parse_if_expr_with_col(branch_col)
    }

    /// Parse an `if` expression using `branch_col` as the exclusive offside floor for any
    /// inline (no-Indent) then/else branch — i.e. inside `()`/`[]`/`{}` where ADR-001
    /// suppresses Indent/Dedent. Statements indented past `branch_col` belong to the branch;
    /// the first statement at or before it ends the branch. An `else if` continuation is
    /// parsed with the SAME `branch_col` so the whole chain shares one offside anchor.
    fn parse_if_expr_with_col(&mut self, branch_col: u32) -> Expr {
        let span = self.current_span();
        let if_column = self.current_column();
        let if_position = self.pos;
        self.advance(); // if
        self.skip_newlines();
        let condition = self.parse_expr();

        self.skip_newlines();
        if self.check(TokenKind::Indent) {
            let span = self.current_span();
            self.diagnostics.push(Diagnostic::error(
                span,
                "`then` must appear on the same line as the condition: `if cond then ...`".to_string(),
            ));
        }
        self.expect_keyword(TokenKind::Then);
        self.skip_newlines();
        let then_branch = if self.check(TokenKind::Indent) {
            self.parse_block()   // consumes INDENT … DEDENT
        } else {
            // No Indent (inline / inside parens): collect the column-delimited then-block so a
            // multi-statement then-branch isn't truncated to its first statement (the ADR-001
            // newline-suppression bug). Single-line `if c then e` reads as a one-expr block.
            self.parse_branch_block(branch_col)
        };

        self.skip_newlines();
        // Offside guard on `else` attachment (the ADR-001 inline/inside-parens case, where no
        // Dedent token closes a nested `if` before its enclosing `if`'s `else`). An `else` whose
        // line-start column is STRICTLY LEFT of this chain's `branch_col` belongs to an enclosing
        // `if`, so leave it for the outer parser instead of greedily binding it here. Without this,
        // a nested `if .. else if ..` inside a `.for(...)`/`.map(...)` lambda body swallows the
        // outer `else` (it becomes dead whenever the inner condition path isn't taken). In the
        // block (Dedent-delimited) case a Dedent already sits between the inner branch and the
        // outer `else`, so `self.check(Else)` is false here for a foreign `else` and the guard is
        // a no-op; for this chain's own `else` the column equals `branch_col`, so it still binds.
        let has_else = self.check(TokenKind::Else) && self.line_start_column() >= branch_col;
        let else_branch = if has_else {
            self.check_else_column(if_position, if_column);
            self.advance();
            self.skip_newlines();
            if self.check(TokenKind::Indent) {
                self.parse_block()
            } else if self.check(TokenKind::If) && self.continues_if_chain(branch_col) {
                // `else if` continues the chain: reuse the opening `if`'s offside floor.
                self.parse_if_expr_with_col(branch_col)
            } else {
                self.parse_branch_block(branch_col)
            }
        } else {
            Expr::NullLit(span)
        };

        // `if` keyword .. end of the last branch. When there is no `else`, the synthesized
        // NullLit sits at the `if` span, so fold to whichever branch ends later.
        let full_span = span
            .to(then_branch.full_span())
            .to(else_branch.full_span());
        self.closed_ifs.push(ClosedIf { position: if_position, column: branch_col, has_else });
        Expr::If {
            condition: Box::new(condition),
            then_branch: Box::new(then_branch),
            else_branch: Box::new(else_branch),
            span,
            full_span,
        }
    }

    /// Whether the `if` under the cursor, just after an `else`, is that `else`'s chain rather than
    /// the first statement of an indented `else` block, which may have statements after it.
    fn continues_if_chain(&self, branch_col: u32) -> bool {
        !self.tokens[self.pos].newline_before || self.current_column() <= branch_col
    }

    pub(crate) fn parse_match_expr(&mut self) -> Expr {
        let span = self.current_span();
        self.advance(); // match
        // Suppress the `is`/`has` infix at the scrutinee's top level so an inline (inside-parens)
        // `match i has 0 => ...` reads `i` as the scrutinee and `has 0 => ...` as the first arm,
        // not `(i has 0)` as a type-test. The flag is reset on entry to any `(`/`[`/`{` group, so
        // a parenthesised `match (x is Foo)` scrutinee still parses its inner `is` test.
        let prev_suppress = self.suppress_is_has;
        self.suppress_is_has = true;
        let scrutinee = self.parse_expr();
        self.suppress_is_has = prev_suppress;
        self.skip_newlines();

        let mut arms = Vec::new();
        if self.check(TokenKind::Indent) {
            // Top-level / block-statement match: arms are an indented block (ADR-001 emits
            // Indent/Dedent here). Unchanged from the original behaviour.
            self.advance();
            loop {
                self.skip_newlines();
                self.reject_indent();
                if self.check(TokenKind::Dedent) || self.is_at_end() {
                    break;
                }
                let loop_start = self.pos;
                arms.push(self.parse_match_arm(None));
                if self.ensure_progress(loop_start) {
                    continue;
                }
            }
            if self.check(TokenKind::Dedent) {
                self.advance();
            }
        } else {
            // Inline / inside parens (ADR-001 suppresses Indent/Dedent/Newline). Use the
            // offside rule: the arms all line up at one column (`arm_col`, taken from the first
            // arm's `is`/`has`/`else`/`when` keyword). An arm-starting keyword at exactly that
            // column is another arm; a token at a column < arm_col, or any non-arm token, ends
            // the match (so a statement dedented to the lambda-body level after the match — e.g.
            // `print(label)` — is NOT swallowed). Each arm body is parsed with `arm_col` as its
            // offside floor so a multi-statement arm body stays together but the next arm (same
            // column) terminates it.
            let mut arm_col: Option<u32> = None;
            loop {
                if self.is_at_end()
                    || self.check(TokenKind::RParen)
                    || self.check(TokenKind::RBracket)
                    || self.check(TokenKind::RBrace)
                    || self.check(TokenKind::Comma)
                    || self.check(TokenKind::Dedent)
                {
                    break;
                }
                if !self.at_match_arm_start() && !self.at_bare_arm() {
                    break;
                }
                let col = self.current_column();
                match arm_col {
                    None => arm_col = Some(col),
                    Some(ac) => {
                        // A subsequent arm must align with the first. A dedent below the arm
                        // column ends the match; a column past it is treated as out-of-block too
                        // (it cannot belong to this match's arm list).
                        if col != ac {
                            break;
                        }
                    }
                }
                arms.push(self.parse_match_arm(arm_col));
            }
        }

        // `match` keyword .. end of the last arm's body (or the scrutinee if there are no arms).
        let full_span = match arms.last() {
            Some(arm) => span.to(arm.body.full_span()),
            None => span.to(scrutinee.full_span()),
        };
        Expr::Match { scrutinee: Box::new(scrutinee), arms, span, full_span }
    }

    /// Run `f` with the `suppress_is_has` scrutinee guard cleared, restoring it afterwards.
    /// Used at delimited-group entry so an inner `is`/`has` type-test parses normally.
    fn without_is_has_suppression(&mut self, f: fn(&mut Self) -> Expr) -> Expr {
        let prev = self.suppress_is_has;
        let prev_floor = self.match_arm_floor;
        self.suppress_is_has = false;
        self.match_arm_floor = None;
        let e = f(self);
        self.suppress_is_has = prev;
        self.match_arm_floor = prev_floor;
        e
    }

    /// A token directly followed by `=>` (e.g. `0 =>`, `Int =>`): not a valid arm head, but treated
    /// as an arm start so `parse_match_arm` reports the clear "must start with `is`" error
    /// instead of the match silently ending and a confusing `expected RParen` appearing.
    fn at_bare_arm(&self) -> bool {
        matches!(self.peek_next_kind(), TokenKind::Arrow)
            && !matches!(self.peek_kind(), TokenKind::Arrow | TokenKind::Newline | TokenKind::Dedent | TokenKind::Indent)
    }

    /// True when the cursor is on a token that can begin a match arm (`is`/`has`/`else`/`when`).
    fn at_match_arm_start(&self) -> bool {
        matches!(
            self.peek_kind(),
            TokenKind::Is | TokenKind::Has | TokenKind::Else | TokenKind::When
        )
    }
}

/// Re-read an expression as the TYPE it spells, for the `T[]` type-in-expression form (see the
/// postfix `[]` case): an identifier (`StopId`, `Int32`), a literal (`"r"`, `3`), `null`, an
/// earlier `T[]`, and `|` / `&` combinations of those (`(A | B)[]` parses its parenthesised
/// operand as a bitwise-or expression). `None` for anything else, which keeps the ordinary index
/// parse (and its diagnostic).
fn expr_as_type(expr: &Expr) -> Option<TypeExpr> {
    match expr {
        Expr::Ident(n, s) => Some(TypeExpr::Named(n.clone(), *s)),
        Expr::StringLit(v, s) => Some(TypeExpr::StringLit(v.clone(), *s)),
        Expr::IntLit(v, None, s) => Some(TypeExpr::IntLit(*v, *s)),
        Expr::NullLit(s) => Some(TypeExpr::Named("Null".to_string(), *s)),
        Expr::TypeRef(t, _, _) => Some(t.clone()),
        Expr::BinaryOp { left, op: op @ (BinOp::BOr | BinOp::BAnd), right, .. } => {
            let is_union = matches!(op, BinOp::BOr);
            let flatten = |t: TypeExpr, out: &mut Vec<TypeExpr>| match t {
                TypeExpr::Union(ms, _) if is_union => out.extend(ms),
                TypeExpr::Intersection(ms, _) if !is_union => out.extend(ms),
                t => out.push(t),
            };
            let mut members = Vec::new();
            flatten(expr_as_type(left)?, &mut members);
            flatten(expr_as_type(right)?, &mut members);
            let span = type_operand_extent(expr);
            Some(if is_union { TypeExpr::Union(members, span) } else { TypeExpr::Intersection(members, span) })
        }
        _ => None,
    }
}

/// The source extent of an expression read as a type by `expr_as_type`. A `BinaryOp`'s own span
/// is just its operator, so a `|` / `&` combination spans its leftmost to its rightmost operand.
fn type_operand_extent(expr: &Expr) -> lin_common::Span {
    match expr {
        Expr::BinaryOp { left, right, .. } => type_operand_extent(left).to(type_operand_extent(right)),
        e => e.full_span(),
    }
}
