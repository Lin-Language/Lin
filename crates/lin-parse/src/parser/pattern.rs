use lin_common::{Diagnostic, Span};
use lin_lex::TokenKind;
use crate::ast::*;
use super::Parser;

impl Parser {
    /// Parse one match arm. `arm_col`, when set, is the offside column of the match's arms
    /// (inline / inside-parens mode, where ADR-001 suppresses Indent/Dedent). The arm body is
    /// then parsed as a column-delimited block whose exclusive floor is `arm_col - 1`: a
    /// multi-statement arm body stays together, but the next arm — aligned at `arm_col` — ends
    /// it, and a statement dedented below the arm column ends the whole match. `None` means the
    /// arms are an Indent/Dedent block (top-level), where the body uses the existing logic.
    pub(crate) fn parse_match_arm(&mut self, arm_col: Option<u32>) -> MatchArm {
        let span = self.current_span();
        let column = self.current_column();
        let pattern = match self.peek_kind() {
            TokenKind::Is => {
                self.advance();
                MatchPattern::Is(self.parse_pattern())
            }
            TokenKind::Has => {
                self.advance();
                MatchPattern::Has(self.parse_pattern())
            }
            TokenKind::Else => {
                self.advance();
                MatchPattern::Else
            }
            _ => {
                // Not `is`/`has`/`else`: a bare token such as `true =>`, `0 =>` or `_ =>` is NOT a
                // catch-all. Report it, then skip to the arrow/guard so the rest of the match (and
                // later errors) still parse. Recover as `else` to avoid cascading diagnostics.
                let span = self.current_span();
                let help = match self.peek_kind() {
                    TokenKind::Ident(n) if n == "_" => "use `else =>` for a catch-all arm".to_string(),
                    TokenKind::True => "did you mean `is true =>`?".to_string(),
                    TokenKind::False => "did you mean `is false =>`?".to_string(),
                    TokenKind::Null => "did you mean `is null =>`?".to_string(),
                    TokenKind::IntLit(..) | TokenKind::FloatLit(..) | TokenKind::StringLit(_) => {
                        let text = self.source_text(span).unwrap_or_else(|| match self.peek_kind() {
                            TokenKind::IntLit(v, _) => v.to_string(),
                            TokenKind::FloatLit(v, _) => v.to_string(),
                            TokenKind::StringLit(s) => format!("{:?}", s),
                            _ => unreachable!(),
                        });
                        format!("did you mean `is {} =>`?", text)
                    }
                    TokenKind::Ident(n)
                        if n.chars().next().map_or(false, |c| c.is_uppercase())
                            && matches!(self.peek_next_kind(), TokenKind::Arrow) =>
                    {
                        format!("did you mean `is {} =>`?", n)
                    }
                    TokenKind::When => {
                        "a guard-only arm needs a head: use `else when <cond> =>` followed by a final `else =>`".to_string()
                    }
                    _ => "write `is <pattern> =>`, `has <pattern> =>` or `else =>`".to_string(),
                };
                self.diagnostics.push(
                    Diagnostic::error(span, "a match arm must start with `is`, `has` or `else`")
                        .with_help(help),
                );
                while !self.is_at_end()
                    && !self.check(TokenKind::Arrow)
                    && !self.check(TokenKind::When)
                    && !self.check(TokenKind::Newline)
                    && !self.check(TokenKind::Dedent)
                {
                    self.advance();
                }
                MatchPattern::Else
            }
        };

        let guard = if self.check(TokenKind::When) {
            self.advance();
            Some(self.parse_expr())
        } else {
            None
        };

        self.expect(TokenKind::Arrow);
        self.skip_newlines();
        let body = if self.check(TokenKind::Indent) {
            self.parse_block()
        } else if let Some(ac) = arm_col {
            // Inline / inside-parens arm: column-delimited block whose EXCLUSIVE floor is the arm
            // column itself. Continuation statements of a multi-statement body are indented past
            // `ac` (kept); the next arm (aligned at `ac`) and any dedent to/below `ac` end this
            // body. The arm head (`has 1 => ...`) shares the arm column, so it correctly ends the
            // previous arm's body rather than being swallowed into it. `match_arm_floor` makes a
            // following `is`/`has` at <= `ac` read as the next arm, not an infix test on the body.
            let prev_floor = self.match_arm_floor;
            self.match_arm_floor = Some(ac);
            let body = self.parse_branch_block(ac);
            self.match_arm_floor = prev_floor;
            body
        } else if let Some(comment) = self.comment_as_body(column).filter(|_| {
            matches!(
                self.peek_kind(),
                TokenKind::Is | TokenKind::Has | TokenKind::Else | TokenKind::Dedent | TokenKind::Eof
            )
        }) {
            Expr::NullLit(comment)
        } else {
            self.parse_expr()
        };
        self.skip_newlines();

        MatchArm { pattern, guard, body, span }
    }

    pub(crate) fn parse_pattern(&mut self) -> Pattern {
        if let Some(written) = self.parse_written_type_pattern() {
            return written;
        }
        match self.peek_kind() {
            TokenKind::LBrace => self.parse_object_pattern(),
            TokenKind::LBracket => self.parse_array_pattern(),
            TokenKind::InvalidString(_) => {
                let span = self.current_span();
                self.report_invalid_string();
                Pattern::Literal(Box::new(Expr::StringLit(String::new(), span)))
            }
            TokenKind::StringLit(_) => {
                let span = self.current_span();
                if let TokenKind::StringLit(s) = self.advance_kind() {
                    Pattern::Literal(Box::new(Expr::StringLit(s, span)))
                } else {
                    unreachable!()
                }
            }
            TokenKind::IntLit(..) => {
                let span = self.current_span();
                if let TokenKind::IntLit(v, suffix) = self.advance_kind() {
                    Pattern::Literal(Box::new(Expr::IntLit(v, suffix, span)))
                } else {
                    unreachable!()
                }
            }
            TokenKind::FloatLit(..) => {
                let span = self.current_span();
                if let TokenKind::FloatLit(v, suffix) = self.advance_kind() {
                    Pattern::Literal(Box::new(Expr::FloatLit(v, suffix, span)))
                } else {
                    unreachable!()
                }
            }
            // A negative literal the lexer did not fold (`-5000000000`).
            TokenKind::Minus => self.parse_array_element_pattern(),
            TokenKind::True => {
                let span = self.current_span();
                self.advance();
                Pattern::Literal(Box::new(Expr::BoolLit(true, span)))
            }
            TokenKind::False => {
                let span = self.current_span();
                self.advance();
                Pattern::Literal(Box::new(Expr::BoolLit(false, span)))
            }
            TokenKind::Null => {
                let span = self.current_span();
                self.advance();
                Pattern::TypeName("Null".to_string(), span)
            }
            TokenKind::Ident(_) => {
                let span = self.current_span();
                let name = self.expect_ident();
                // If starts with uppercase, it's a type name
                if name.chars().next().is_some_and(|c| c.is_uppercase()) {
                    Pattern::TypeName(name, span)
                } else {
                    Pattern::Ident(name, span)
                }
            }
            _ => {
                let span = self.current_span();
                if matches!(
                    self.peek_kind(),
                    TokenKind::Indent | TokenKind::Dedent | TokenKind::Newline | TokenKind::Eof
                ) {
                    self.error_missing_expression();
                }
                if !self.ignore_keyword() {
                    self.advance();
                }
                Pattern::Wildcard(span)
            }
        }
    }

    pub(crate) fn parse_object_pattern(&mut self) -> Pattern {
        let span = self.current_span();
        self.advance(); // {
        self.skip_newlines();
        let mut fields = Vec::new();
        let mut rest = None;

        while !self.check(TokenKind::RBrace) && !self.is_at_end() {
            let loop_start = self.pos;
            if self.check(TokenKind::DotDotDot) {
                self.advance();
                rest = Some(self.expect_ident());
                if self.check(TokenKind::Comma) {
                    self.advance();
                }
                self.skip_newlines();
                continue;
            }

            // Could be "key": pattern or just name (shorthand)
            let bad_key = self.report_invalid_string();
            if bad_key || matches!(self.peek_kind(), TokenKind::StringLit(_)) {
                let key_span = self.current_span();
                let key = if bad_key { String::new() } else if let TokenKind::StringLit(s) = self.advance_kind() { s } else { String::new() };
                if self.check(TokenKind::Colon) {
                    self.advance();
                    self.skip_newlines();
                    // Check if there's a literal value pattern (for tagged unions like "type": "success")
                    let value_pat = match self.peek_kind() {
                        TokenKind::StringLit(_) => {
                            let vs = self.current_span();
                            if let TokenKind::StringLit(s) = self.advance_kind() {
                                // Check if next is comma or } - then it's a value literal pattern
                                Some(Expr::StringLit(s.clone(), vs))
                            } else {
                                None
                            }
                        }
                        // Other scalar literal sub-patterns (`"n": 0`, `"c": null`, `"ok": true`)
                        // are value constraints too, exactly like the string case above.
                        TokenKind::Minus => {
                            let vs = self.current_span();
                            self.advance();
                            match self.peek_kind() {
                                TokenKind::IntLit(..) => {
                                    let is_ = self.current_span();
                                    if let TokenKind::IntLit(v, suffix) = self.advance_kind() {
                                        Some(Expr::IntLit(v.wrapping_neg(), suffix, vs.to(is_)))
                                    } else {
                                        None
                                    }
                                }
                                TokenKind::FloatLit(..) => {
                                    let is_ = self.current_span();
                                    if let TokenKind::FloatLit(v, suffix) = self.advance_kind() {
                                        Some(Expr::FloatLit(-v, suffix, vs.to(is_)))
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            }
                        }
                        TokenKind::IntLit(..) => {
                            let vs = self.current_span();
                            if let TokenKind::IntLit(v, suffix) = self.advance_kind() {
                                Some(Expr::IntLit(v, suffix, vs))
                            } else {
                                None
                            }
                        }
                        TokenKind::FloatLit(..) => {
                            let vs = self.current_span();
                            if let TokenKind::FloatLit(v, suffix) = self.advance_kind() {
                                Some(Expr::FloatLit(v, suffix, vs))
                            } else {
                                None
                            }
                        }
                        TokenKind::True | TokenKind::False => {
                            let vs = self.current_span();
                            let b = matches!(self.peek_kind(), TokenKind::True);
                            self.advance();
                            Some(Expr::BoolLit(b, vs))
                        }
                        TokenKind::Null => {
                            let vs = self.current_span();
                            self.advance();
                            Some(Expr::NullLit(vs))
                        }
                        _ => {
                            let pat = self.parse_binding_pattern();
                            fields.push(ObjectPatternField { key: Some(key), pattern: pat, value_pattern: None });
                            if self.check(TokenKind::Comma) { self.advance(); }
                            self.skip_newlines();
                            continue;
                        }
                    };
                    if let Some(vp) = value_pat {
                        fields.push(ObjectPatternField {
                            key: Some(key),
                            // A value constraint binds nothing (no hidden `key` binding).
                            pattern: Pattern::Wildcard(key_span),
                            value_pattern: Some(vp),
                        });
                    }
                } else {
                    fields.push(ObjectPatternField {
                        key: Some(key.clone()),
                        pattern: Pattern::Ident(key, key_span),
                        value_pattern: None,
                    });
                }
            } else {
                // Shorthand: name
                let name_span = self.current_span();
                let name = self.expect_ident();
                fields.push(ObjectPatternField {
                    key: Some(name.clone()),
                    pattern: Pattern::Ident(name, name_span),
                    value_pattern: None,
                });
            }

            if self.check(TokenKind::Comma) {
                self.advance();
            }
            self.skip_newlines();
            if self.ensure_progress(loop_start) {
                continue;
            }
        }
        self.expect(TokenKind::RBrace);
        Pattern::Object(fields, rest, span)
    }

    pub(crate) fn parse_array_pattern(&mut self) -> Pattern {
        let span = self.current_span();
        self.advance(); // [
        self.skip_newlines();
        let mut elements = Vec::new();
        let mut rest = None;

        while !self.check(TokenKind::RBracket) && !self.is_at_end() {
            let loop_start = self.pos;
            if self.check(TokenKind::DotDotDot) {
                self.advance();
                rest = Some(self.expect_ident());
            } else {
                elements.push(self.parse_array_element_pattern());
            }
            if self.check(TokenKind::Comma) {
                self.advance();
            }
            self.skip_newlines();
            if self.ensure_progress(loop_start) {
                continue;
            }
        }
        self.expect(TokenKind::RBracket);
        Pattern::Array(elements, rest, span)
    }

    /// One element of an array pattern: a scalar literal (`1`, `-2.5`, `"s"`, `true`) is a value
    /// constraint, `null` a `Null` type test; anything else is a binding / nested pattern. The
    /// checker rejects literals in irrefutable destructuring (`val`/params).
    fn parse_array_element_pattern(&mut self) -> Pattern {
        let span = self.current_span();
        match self.peek_kind() {
            TokenKind::StringLit(_) | TokenKind::IntLit(..) | TokenKind::FloatLit(..)
            | TokenKind::True | TokenKind::False => self.parse_pattern(),
            TokenKind::Null => self.parse_pattern(),
            TokenKind::Minus => {
                self.advance();
                match self.peek_kind() {
                    TokenKind::IntLit(..) => {
                        let full = span.to(self.current_span());
                        if let TokenKind::IntLit(v, suffix) = self.advance_kind() {
                            return Pattern::Literal(Box::new(Expr::IntLit(v.wrapping_neg(), suffix, full)));
                        }
                        unreachable!()
                    }
                    TokenKind::FloatLit(..) => {
                        let full = span.to(self.current_span());
                        if let TokenKind::FloatLit(v, suffix) = self.advance_kind() {
                            return Pattern::Literal(Box::new(Expr::FloatLit(-v, suffix, full)));
                        }
                        unreachable!()
                    }
                    _ => {
                        self.diagnostics.push(
                            Diagnostic::error(span, "`-` in a pattern must be followed by a number literal")
                                .with_help("negative literals look like `-1` or `-2.5`; bind a name without the `-`"),
                        );
                        Pattern::Wildcard(span)
                    }
                }
            }
            _ => self.parse_binding_pattern(),
        }
    }

    /// A type test spelled out: `T[]`, `(A | B)[]`, `{ "k": T }[]` or `{ String: T }`, each with any
    /// number of `[]`. None for every other pattern, having consumed nothing.
    fn parse_written_type_pattern(&mut self) -> Option<Pattern> {
        let span = self.current_span();
        let ty = match self.peek_kind() {
            TokenKind::Ident(name)
                if name.starts_with(char::is_uppercase) && self.list_suffix_at(1) =>
            {
                TypeExpr::Named(self.expect_ident(), span)
            }
            // A record type, which alone reads as a record pattern, is a type once it is a list.
            TokenKind::LBrace if self.closed_before_list_suffix() && !self.starts_index_signature() => {
                self.parse_type_primary()
            }
            TokenKind::LParen if self.closed_before_list_suffix() => {
                self.advance();
                self.skip_newlines();
                let inner = self.parse_type_expr();
                self.skip_newlines();
                self.expect(TokenKind::RParen);
                inner
            }
            // A record pattern's keys are quoted or stand alone, so `name:` starts a map type.
            TokenKind::LBrace if self.starts_index_signature() => {
                self.advance();
                self.skip_newlines();
                let key = self.parse_type_expr();
                self.expect(TokenKind::Colon);
                self.skip_newlines();
                let value = self.parse_type_expr();
                self.skip_newlines();
                self.expect(TokenKind::RBrace);
                TypeExpr::IndexSig(Box::new(key), Box::new(value), span)
            }
            _ => return None,
        };
        let mut ty = ty;
        while self.list_suffix_at(0) {
            self.advance();
            self.advance();
            ty = TypeExpr::Array(Box::new(ty), Span::dummy());
        }
        Some(Pattern::Type(Box::new(ty), span))
    }

    /// Whether `[]` starts `offset` tokens ahead, on the same line as the token before it: a `[` on
    /// a later line begins the next expression.
    fn list_suffix_at(&self, offset: usize) -> bool {
        let at = self.pos + offset;
        matches!(self.tokens.get(at), Some(open) if matches!(open.kind, TokenKind::LBracket) && !open.newline_before)
            && matches!(self.tokens.get(at + 1), Some(close) if matches!(close.kind, TokenKind::RBracket))
    }

    /// Whether the parentheses or braces opening here are closed and followed by `[]`.
    fn closed_before_list_suffix(&self) -> bool {
        let mut depth = 0usize;
        for (offset, token) in self.tokens[self.pos..].iter().enumerate() {
            match token.kind {
                TokenKind::LParen | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBrace => {
                    depth -= 1;
                    if depth == 0 {
                        return self.list_suffix_at(offset + 1);
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn starts_index_signature(&self) -> bool {
        let mut after = self.tokens[self.pos + 1..]
            .iter()
            .map(|t| &t.kind)
            .filter(|k| !matches!(k, TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent));
        matches!(after.next(), Some(TokenKind::Ident(_))) && matches!(after.next(), Some(TokenKind::Colon))
    }

    pub(crate) fn parse_binding_pattern(&mut self) -> Pattern {
        if let Some(written) = self.parse_written_type_pattern() {
            return written;
        }
        match self.peek_kind() {
            TokenKind::LBrace => self.parse_object_pattern(),
            TokenKind::LBracket => self.parse_array_pattern(),
            TokenKind::Ident(_) => {
                let span = self.current_span();
                let name = self.expect_ident();
                Pattern::Ident(name, span)
            }
            _ => {
                let span = self.current_span();
                if !self.ignore_keyword() {
                    self.advance();
                }
                Pattern::Wildcard(span)
            }
        }
    }
}

#[cfg(test)]
mod bare_match_arm_tests {
    use super::*;
    use lin_lex::Lexer;

    fn diags(source: &str) -> Vec<Diagnostic> {
        let tokens = Lexer::new(source, 0).tokenize();
        let mut parser = Parser::new(tokens).with_source(source);
        let _ = parser.parse_module();
        parser.diagnostics
    }

    fn arm_src(arm: &str) -> String {
        format!("val f = (x: Int) =>\n  match x\n    {arm} => 1\n    else => 2\n")
    }

    fn assert_bad(arm: &str, help: &str) {
        let d = diags(&arm_src(arm));
        assert_eq!(d.len(), 1, "`{arm} =>`: expected exactly one diagnostic, got {d:?}");
        assert!(d[0].message.contains("must start with `is`, `has` or `else`"), "{:?}", d[0]);
        let h = d[0].help.as_deref().unwrap_or("");
        assert!(h.contains(help), "`{arm} =>`: help {h:?} should contain {help:?}");
    }

    #[test]
    fn bare_true_is_an_error() {
        assert_bad("true", "is true =>");
    }
    #[test]
    fn bare_int_is_an_error() {
        assert_bad("0", "is 0 =>");
    }
    #[test]
    fn bare_string_is_an_error() {
        assert_bad("\"x\"", "is \"x\" =>");
    }
    #[test]
    fn bare_underscore_is_an_error() {
        assert_bad("_", "use `else =>`");
    }
    #[test]
    fn bare_array_pattern_is_an_error() {
        assert_bad("[a]", "is <pattern> =>");
    }

    #[test]
    fn later_arms_still_parse_after_a_bad_arm() {
        let src = "val f = (x: Int) =>\n  match x\n    0 => 1\n    is 1 => 2\n    \"x\" => 3\n    else => 4\n";
        assert_eq!(diags(src).len(), 2, "both bad arms should be reported");
    }

    #[test]
    fn valid_arms_have_no_diagnostics() {
        let src = "val f = (x: Int) =>\n  return match x\n    is 0 => 1\n    has 1 => 2\n    is Int when x > 5 => 3\n    else => 4\n";
        assert!(diags(src).is_empty(), "{:?}", diags(src));
    }
}

#[cfg(test)]
mod written_type_pattern_tests {
    use super::*;
    use crate::formatter::fmt_type;
    use lin_lex::Lexer;

    fn pattern_of(source: &str) -> (Pattern, Vec<Diagnostic>) {
        let tokens = Lexer::new(source, 0).tokenize();
        let mut parser = Parser::new(tokens).with_source(source);
        (parser.parse_pattern(), parser.diagnostics)
    }

    #[test]
    fn list_and_map_types_are_types() {
        for written in ["Int32[]", "Ints[][]", "(Int32 | String)[]", "{ \"a\": Int32 }[]", "{ String: Int32 }", "{ String: Int32[] }[]"] {
            let (pattern, diagnostics) = pattern_of(written);
            assert!(diagnostics.is_empty(), "{written}: {diagnostics:?}");
            let Pattern::Type(ty, _) = pattern else { panic!("{written} parsed as {pattern:?}") };
            assert_eq!(fmt_type(&ty), written);
        }
    }

    #[test]
    fn other_patterns_keep_their_meaning() {
        assert!(matches!(pattern_of("[Int32, String]").0, Pattern::Array(..)));
        assert!(matches!(pattern_of("{ \"a\": Int32 }").0, Pattern::Object(..)));
        assert!(matches!(pattern_of("{ name }").0, Pattern::Object(..)));
        assert!(matches!(pattern_of("Foo\n[]").0, Pattern::TypeName(..)));
        assert!(matches!(pattern_of("(x\n  [])").0, Pattern::Wildcard(..)));
    }
}
