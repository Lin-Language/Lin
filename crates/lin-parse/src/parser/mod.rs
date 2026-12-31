use lin_common::{Diagnostic, Span};
use lin_lex::{Token, TokenKind};
use crate::ast::*;

mod stmt;
mod expr;
mod function;
mod pattern;
mod types;
mod layout;

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    pub diagnostics: Vec<Diagnostic>,
    warnings: Vec<Diagnostic>,
    /// Keywords written where a pattern binds a name, which nothing is bound to.
    ignored_keywords: Vec<&'static str>,
    /// Number of diagnostics at the start of the current statement parse.
    /// Used to detect whether an error occurred during a statement so we can synchronize.
    error_count_at_stmt_start: usize,
    /// When true, `parse_is_has_expr` will NOT consume a trailing `is`/`has` infix operator.
    /// Set only while parsing an inline (inside-parens) match scrutinee, where ADR-001
    /// suppresses the Newline that would otherwise terminate the scrutinee before the first
    /// `has`/`is` arm. Reset to false on entry to any delimited group (`(`/`[`/`{`) so a
    /// parenthesised `match (x is Foo) ...` scrutinee still parses the inner `is` test.
    suppress_is_has: bool,
    /// When set, the arm column of an inline (inside-parens) match currently being parsed. An
    /// `is`/`has` token at a column <= this floor begins the NEXT arm, not an infix type-test
    /// on the current arm body, so `parse_is_has_expr` declines to consume it. An `is`/`has`
    /// written inline within a body (`has 0 => x is Foo`) is at a strictly greater column and so
    /// is still parsed as an infix test. Reset on entry to any delimited group.
    match_arm_floor: Option<u32>,
    /// When true, the type expression currently being parsed sits in a function-literal RETURN
    /// position, where a trailing `=>` after the type is the function BODY arrow, not a type-level
    /// arrow. This disambiguates a parenthesised (grouped) function return type such as
    /// `(h): ((AnyVal) => AnyVal) => body`: the outer parens group a complete function type, so the
    /// `=>` that follows them belongs to the body, not the type. Without this, the type parser
    /// greedily consumes the body arrow and then fails to parse the value lambda as a type.
    /// Read-and-cleared at the outermost type primary so nested types parse with normal rules
    /// (a genuine higher-order type alias `((AnyVal) => AnyVal) => AnyVal` is unaffected — it is never
    /// parsed in return position).
    in_return_type: bool,
    /// Set true whenever `parse_or_expr`/`parse_and_expr` consume an `||`/`&&` operator at their
    /// OWN nesting level (i.e. not inside parentheses — a parenthesised group resets it to false on
    /// entry to the `(`). `parse_coalesce_expr` reads this immediately after parsing each `??`
    /// operand to enforce the JS-style "no unparenthesised mix of `??` with `&&`/`||`" rule
    /// (ADR-005). It is a transient signal, snapshotted and reset by `parse_coalesce_expr`.
    produced_unparenthesized_logical: bool,
    /// Original source as chars (token spans are char offsets). Optional: only used to quote
    /// the exact source text of a token in diagnostic hints. Set via `with_source`.
    source: Option<std::rc::Rc<Vec<char>>>,
    /// The column of each column-delimited block being parsed, outermost first.
    block_columns: Vec<u32>,
    closed_ifs: Vec<layout::ClosedIf>,
}

impl Parser {
    pub fn new(mut tokens: Vec<Token>) -> Self {
        // A literal with no value is reported here, once, and parsed on as a zero.
        let mut diagnostics = Vec::new();
        for token in &mut tokens {
            if let TokenKind::InvalidNumber(message) = &token.kind {
                diagnostics.push(Diagnostic::error(token.span, message.clone()));
                token.kind = TokenKind::IntLit(0, None);
            }
        }
        Self { tokens, pos: 0, diagnostics, warnings: Vec::new(), ignored_keywords: Vec::new(), error_count_at_stmt_start: 0, suppress_is_has: false, match_arm_floor: None, in_return_type: false, produced_unparenthesized_logical: false, source: None, block_columns: Vec::new(), closed_ifs: Vec::new() }
    }

    /// Attach the source text so diagnostics can quote tokens verbatim (e.g. `is 1.0 =>`).
    pub fn with_source(mut self, source: &str) -> Self {
        self.source = Some(std::rc::Rc::new(source.chars().collect()));
        self
    }

    /// Exact source text covered by `span`, when the source was attached.
    pub(crate) fn source_text(&self, span: Span) -> Option<String> {
        let src = self.source.as_ref()?;
        let (a, b) = (span.start as usize, span.end as usize);
        if a < b && b <= src.len() { Some(src[a..b].iter().collect()) } else { None }
    }

    /// Kind of the token after the current one.
    pub(crate) fn peek_next_kind(&self) -> TokenKind {
        self.tokens.get(self.pos + 1).map(|t| t.kind.clone()).unwrap_or(TokenKind::Eof)
    }

    pub fn parse_module(&mut self) -> Module {
        let mut statements = Vec::new();
        self.skip_newlines();
        while !self.is_at_end() {
            self.error_count_at_stmt_start = self.diagnostics.len();
            if self.diagnostics.is_empty() {
                self.reject_indent();
                self.check_statement_column(1);
            }
            if let Some(stmt) = self.parse_statement() {
                statements.push(stmt);
            }
            // If the statement parse produced a new error, synchronize to the
            // next statement boundary so subsequent statements still parse cleanly.
            if self.diagnostics.len() > self.error_count_at_stmt_start {
                self.synchronize();
            }
            self.skip_newlines();
        }
        Module {
            span: Span::dummy(),
            statements,
            warnings: std::mem::take(&mut self.warnings),
        }
    }

    pub(crate) fn skip_continuation_newline(&mut self, expected: TokenKind) {
        if self.check(TokenKind::Newline) {
            let saved = self.pos;
            self.skip_newlines();
            if std::mem::discriminant(&self.peek_kind()) == std::mem::discriminant(&expected) {
                // Continuation line — stay at new position
            } else {
                self.pos = saved;
            }
        }
    }

    /// True when the next two tokens have the given kinds AND are adjacent in the source
    /// (no whitespace between them), so `> >` (generic close) is not mistaken for `>>`.
    pub(crate) fn adjacent_pair(&self, first: TokenKind, second: TokenKind) -> bool {
        if self.pos + 1 >= self.tokens.len() {
            return false;
        }
        let a = &self.tokens[self.pos];
        let b = &self.tokens[self.pos + 1];
        std::mem::discriminant(&a.kind) == std::mem::discriminant(&first)
            && std::mem::discriminant(&b.kind) == std::mem::discriminant(&second)
            && a.span.file_id == b.span.file_id
            && a.span.end == b.span.start
    }

    // --- Helpers ---

    pub(crate) fn prev_was_dedent(&self) -> bool {
        if self.pos == 0 { return false; }
        matches!(self.tokens[self.pos - 1].kind, TokenKind::Dedent)
    }

    /// True when the current token begins a new source line (a newline precedes it), even one
    /// suppressed inside `()`/`[]`/`{}` (ADR-001). Used to stop a line-leading postfix `[`/`(`
    /// from gluing onto the previous expression as an index/call inside an inline lambda body.
    pub(crate) fn at_line_start(&self) -> bool {
        self.pos < self.tokens.len() && self.tokens[self.pos].newline_before
    }

    pub(crate) fn peek_kind(&self) -> TokenKind {
        if self.pos < self.tokens.len() {
            self.tokens[self.pos].kind.clone()
        } else {
            TokenKind::Eof
        }
    }

    pub(crate) fn check(&self, kind: TokenKind) -> bool {
        std::mem::discriminant(&self.peek_kind()) == std::mem::discriminant(&kind)
    }

    pub(crate) fn check_ahead(&self, kind: TokenKind, offset: usize) -> bool {
        let idx = self.pos + offset;
        if idx < self.tokens.len() {
            std::mem::discriminant(&self.tokens[idx].kind) == std::mem::discriminant(&kind)
        } else {
            false
        }
    }

    pub(crate) fn advance(&mut self) -> &Token {
        let tok = &self.tokens[self.pos.min(self.tokens.len() - 1)];
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    pub(crate) fn advance_kind(&mut self) -> TokenKind {
        let kind = self.peek_kind();
        self.advance();
        kind
    }

    /// True when a source newline separates the cursor token from the previous one, including
    /// newlines suppressed inside `()`/`[]`/`{}` (ADR-001).
    pub(crate) fn newline_before_current(&self) -> bool {
        self.tokens.get(self.pos).is_some_and(|t| t.newline_before)
    }

    pub(crate) fn current_span(&self) -> Span {
        if self.pos < self.tokens.len() {
            self.tokens[self.pos].span
        } else {
            Span::dummy()
        }
    }

    /// Span of the most-recently-consumed token (the one just before the cursor). Used to
    /// recover the full extent of a delimiter-closed compound node after its closing token has
    /// been consumed via `expect(...)`/`advance()`. Returns `Span::dummy()` at the start of the
    /// stream. Does NOT alter the cursor — pure lookbehind. This feeds the additive
    /// `Expr::full_span` only; the unchanged `span` is still snapshotted from `current_span()`
    /// at the node's opening token.
    pub(crate) fn prev_span(&self) -> Span {
        if self.pos == 0 {
            Span::dummy()
        } else {
            self.tokens[self.pos - 1].span
        }
    }

    /// 1-based source column of the current token (0 at end of stream). Used ONLY by the
    /// inline-block / control-flow-branch parsers to apply the offside rule inside `()`/`[]`/`{}`
    /// where ADR-001 suppresses Indent/Dedent/Newline. Does not consult or alter the token
    /// stream shape.
    pub(crate) fn current_column(&self) -> u32 {
        if self.pos < self.tokens.len() {
            self.tokens[self.pos].column
        } else {
            0
        }
    }

    /// 1-based column of the FIRST token on the current token's source line — i.e. the
    /// indentation of the statement/line the current token sits on, found by scanning back
    /// over tokens with no source newline before them (`newline_before == false`).
    ///
    /// This is the right offside anchor for a control-flow branch whose keyword is NOT at the
    /// start of its line — e.g. `val x = if cond then\n  A\nelse\n  B`: the `if` keyword is far
    /// to the right, but its wrapped branches are indented relative to the enclosing statement
    /// (`val`), not the keyword. Anchoring on the keyword column would set an impossibly high
    /// floor and collapse the branch to empty (then orphan the `else`). Inside `()`/`[]`/`{}`
    /// the lexer still records real columns (ADR-001 suppresses Indent/Dedent, not columns).
    pub(crate) fn line_start_column(&self) -> u32 {
        if self.pos >= self.tokens.len() {
            return 0;
        }
        let mut i = self.pos;
        while i > 0
            && !self.tokens[i].newline_before
            && !matches!(self.tokens[i - 1].kind, TokenKind::Indent | TokenKind::Dedent | TokenKind::Newline)
        {
            i -= 1;
        }
        self.tokens[i].column
    }

    pub(crate) fn expect(&mut self, kind: TokenKind) {
        if self.check(kind.clone()) {
            self.advance();
        } else {
            let span = self.current_span();
            let got = self.peek_kind();
            self.diagnostics.push(Diagnostic::error(
                span,
                format!("expected {:?}, got {:?}", kind, got),
            ));
        }
    }

    /// True if the current token can begin a `val`/`var` binding target (a name or a
    /// destructuring pattern). Used to detect a missing binding name *before* the
    /// generic pattern parser eats the `:`/`=` that should anchor recovery.
    pub(crate) fn is_binding_target_start(&self) -> bool {
        matches!(
            self.peek_kind(),
            TokenKind::Ident(_) | TokenKind::LBrace | TokenKind::LBracket
        ) || self.peek_kind().keyword().is_some() && (self.check_ahead(TokenKind::Colon, 1) || self.check_ahead(TokenKind::Eq, 1))
    }

    /// Where a name is wanted and a reserved word stands: report it and take the word as the name, so
    /// the rest of the declaration parses.
    pub(crate) fn keyword_as_name(&mut self) -> Option<String> {
        let word = self.peek_kind().keyword()?;
        let span = self.current_span();
        self.diagnostics.push(Diagnostic::error(span, format!("`{word}` is a keyword and cannot be used as a name")));
        self.advance();
        Some(word.to_string())
    }

    /// Emit the clear, shared "missing name" diagnostic for a `val`/`var` declaration
    /// whose binding name is absent (e.g. `val: T = ...`). `kind` is `"val"` or `"var"`.
    pub(crate) fn missing_binding_name(&mut self, kind: &str, span: Span) {
        self.diagnostics.push(
            Diagnostic::error(span, format!("missing name for this `{}` binding", kind))
                .with_help(format!(
                    "a `{kind}` declaration needs a name: `{kind} name: Type = value`"
                )),
        );
    }


    /// A keyword where a pattern binds a name has always matched without binding, so it stays
    /// accepted, with a warning.
    pub(crate) fn ignore_keyword(&mut self) -> bool {
        let Some(word) = self.peek_kind().keyword() else { return false };
        let span = self.current_span();
        self.warnings.push(Diagnostic::warning(span, format!("`{word}` is a keyword, so nothing is bound to it; use another name")));
        self.ignored_keywords.push(word);
        self.advance();
        true
    }

    /// Whether the current token is a keyword some pattern tried to bind.
    pub(crate) fn at_ignored_keyword(&self) -> Option<&'static str> {
        self.peek_kind().keyword().filter(|word| self.ignored_keywords.contains(word))
    }

    pub(crate) fn expect_keyword(&mut self, kind: TokenKind) {
        self.expect(kind);
    }

    /// Expect a contextual keyword: an ordinary identifier whose text equals `word`,
    /// used in a grammatical position where it is unambiguous (e.g. `from` after an
    /// import binding list). Advances past it on match; otherwise emits a diagnostic
    /// and leaves the cursor in place. `from` is NOT a reserved word -- it lexes as an
    /// `Ident`, so this is how the import parser recognises the separator.
    pub(crate) fn expect_contextual_keyword(&mut self, word: &str) {
        if let TokenKind::Ident(name) = self.peek_kind() {
            if name == word {
                self.advance();
                return;
            }
        }
        let span = self.current_span();
        let got = self.peek_kind();
        self.diagnostics.push(Diagnostic::error(
            span,
            format!("expected '{}', got {:?}", word, got),
        ));
    }

    pub(crate) fn expect_ident(&mut self) -> String {
        if let TokenKind::Ident(name) = self.peek_kind() {
            self.advance();
            name
        } else if let Some(word) = self.keyword_as_name() {
            word
        } else {
            let span = self.current_span();
            let got = self.peek_kind();
            self.diagnostics.push(Diagnostic::error(
                span,
                format!("expected identifier, got {:?}", got),
            ));
            String::new()
        }
    }

    /// If the current token is a string literal with an invalid escape (`InvalidString`), report
    /// its diagnostic, consume it and return true. Lets every string-expecting site (keys, types,
    /// patterns, imports) give the clear escape error instead of a generic one (#197).
    pub(crate) fn report_invalid_string(&mut self) -> bool {
        if let TokenKind::InvalidString(msg) = self.peek_kind() {
            let span = self.current_span();
            self.diagnostics.push(Diagnostic::error(span, msg));
            self.advance();
            true
        } else {
            false
        }
    }

    pub(crate) fn expect_string(&mut self) -> String {
        if self.report_invalid_string() {
            return String::new();
        }
        if let TokenKind::StringLit(s) = self.peek_kind() {
            self.advance();
            s
        } else {
            let span = self.current_span();
            let got = self.peek_kind();
            self.diagnostics.push(Diagnostic::error(
                span,
                format!("expected string literal, got {:?}", got),
            ));
            String::new()
        }
    }

    pub(crate) fn skip_newlines(&mut self) {
        while self.check(TokenKind::Newline) {
            self.advance();
        }
    }

    /// No-progress backstop for delimiter-bounded loops. Call at the bottom of a loop
    /// body with the cursor position recorded at the top. If the cursor did not advance,
    /// the loop would spin forever on an unexpected token whose handler (e.g. a
    /// non-advancing `expect_*`) consumed nothing — so emit a diagnostic, skip one token
    /// to guarantee termination, and return `true` to signal the caller may continue.
    /// Returns `false` when progress was made (the common case). A parser must always
    /// make progress and emit diagnostics — it must never hang.
    pub(crate) fn ensure_progress(&mut self, start_pos: usize) -> bool {
        if self.pos == start_pos {
            let span = self.current_span();
            let got = self.peek_kind();
            self.diagnostics.push(Diagnostic::error(
                span,
                format!("unexpected {:?}", got),
            ));
            self.advance();
            true
        } else {
            false
        }
    }

    /// True when the upcoming token(s) are one or more Newlines followed by a `|`.
    /// Pure lookahead — does not advance. Used to recognise a union-variant `|` that
    /// continues onto the next line when the first variant had no leading pipe.
    pub(crate) fn newline_precedes_pipe(&self) -> bool {
        if !self.check(TokenKind::Newline) {
            return false;
        }
        let mut i = self.pos;
        while matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Newline)) {
            i += 1;
        }
        matches!(self.tokens.get(i).map(|t| &t.kind), Some(TokenKind::Pipe))
    }

    pub(crate) fn skip_newlines_and_indent(&mut self) {
        while matches!(self.peek_kind(), TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent) {
            self.advance();
        }
    }

    pub(crate) fn is_at_end(&self) -> bool {
        self.pos >= self.tokens.len() || self.tokens[self.pos].kind == TokenKind::Eof
    }

    /// Advance past tokens until we reach a statement boundary:
    /// a Newline/Dedent at the top level, or EOF.
    /// This lets parse_module continue reporting errors for later statements.
    pub(crate) fn synchronize(&mut self) {
        // Skip to the next top-level statement boundary so a localized syntax error doesn't cascade
        // through the rest of the module.
        //
        // INDENT/DEDENT/Newline tokens are SUPPRESSED inside `( ) [ ] { }` (ADR-001). So a syntax
        // error DEEP inside a delimited group (e.g. a broken lambda passed to `xs.for( … )`) leaves
        // the next statement keyword INSIDE that still-open group — often an indented `var`/`val` in
        // the construct's body. Stopping there resumes parsing in the middle of the broken construct
        // and mis-parses everything after it (the cascade that hides the real error and produces
        // spurious "unknown type" diagnostics for the declarations below).
        //
        // Key invariant: a Newline/Dedent can ONLY appear once we are back OUTSIDE every delimiter,
        // so it is always a safe boundary. The only trap is stopping at an INDENTED keyword first.
        // We therefore accept a statement keyword as a recovery point ONLY at module column
        // (column 1); an indented keyword (column > 1, i.e. inside the broken construct) is skipped
        // like any other token until we reach the first Newline/Dedent — which lands us cleanly past
        // the whole broken delimited group.
        loop {
            match self.peek_kind() {
                TokenKind::Eof => break,
                TokenKind::Newline | TokenKind::Dedent => {
                    self.advance();
                    break;
                }
                // Stop before a TOP-LEVEL statement keyword so the next loop iteration in
                // parse_module picks it up cleanly. Indented keywords (inside a broken delimited
                // group) are NOT recovery points — skip them.
                TokenKind::Val
                | TokenKind::Var
                | TokenKind::Type
                | TokenKind::Import
                | TokenKind::Export
                    if self.tokens.get(self.pos).map(|t| t.column).unwrap_or(0) == 1 =>
                {
                    break
                }
                _ => { self.advance(); }
            }
        }
    }
}

#[cfg(test)]
mod hang_regression_tests {
    use super::*;
    use lin_lex::Lexer;

    /// Parse `source` and return the diagnostics. The mere fact that this function
    /// RETURNS is the regression assertion: on the pre-fix parser each of these inputs
    /// spun forever in a delimiter-bounded loop whose unexpected token was neither the
    /// closing delimiter nor a comma, and whose handler (a non-advancing `expect_*`)
    /// made no progress. A parser must always terminate and emit diagnostics.
    fn diagnostics_for(source: &str) -> Vec<Diagnostic> {
        let mut lexer = Lexer::new(source, 0);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let _module = parser.parse_module();
        parser.diagnostics
    }

    #[test]
    fn object_pattern_with_non_ident_shorthand_terminates_with_error() {
        // `parse_object_pattern` shorthand branch called the non-advancing `expect_ident`
        // on an IntLit → infinite loop. Must terminate and report an error.
        let diags = diagnostics_for("val { 1 } = x\n");
        assert!(!diags.is_empty(), "expected a diagnostic for `val {{ 1 }} = x`");
    }

    #[test]
    fn import_with_non_ident_binding_terminates_with_error() {
        let diags = diagnostics_for("import { 1 } from \"x\"\n");
        assert!(!diags.is_empty(), "expected a diagnostic for `import {{ 1 }} from`");
    }

    #[test]
    fn foreign_import_with_non_val_line_terminates_with_error() {
        // `parse_foreign_import` expected `val` to open each binding; a non-`val` first
        // line left `expect_keyword(Val)` non-advancing → infinite loop.
        let src = "import foreign \"x\"\n  notval y: Int32\n";
        let diags = diagnostics_for(src);
        assert!(!diags.is_empty(), "expected a diagnostic for foreign import non-val line");
    }

    #[test]
    fn param_object_pattern_with_non_ident_terminates_with_error() {
        // Reached via `parse_param` → `parse_object_pattern`: `({ 1 }) => 0`.
        let diags = diagnostics_for("val f = ({ 1 }) => 0\n");
        assert!(!diags.is_empty(), "expected a diagnostic for `({{ 1 }}) =>`");
    }

    #[test]
    fn match_arm_object_pattern_with_non_ident_terminates_with_error() {
        // Reached via a match arm pattern: `has { 1 } => ...`.
        let src = "val r = match x\n  has { 1 } => 0\n  else => 1\n";
        let diags = diagnostics_for(src);
        assert!(!diags.is_empty(), "expected a diagnostic for `has {{ 1 }} =>`");
    }

    #[test]
    fn delimiter_aware_recovery_keeps_later_top_level_declarations() {
        // A syntax error DEEP inside a delimited call — where Newline/Dedent are suppressed
        // (ADR-001) and the construct body contains an indented `var`/`val` keyword — must not
        // cascade. `synchronize()` must skip PAST the whole broken group (only stopping at a
        // statement keyword at module column 1, or a Newline/Dedent which can only appear once we
        // are outside every delimiter) so the `type`/`val` declarations AFTER the broken construct
        // are still parsed. Before the fix, recovery stopped at the indented `var bp` inside the
        // group and mis-parsed everything below — `type Foo` was never produced, yielding spurious
        // "unknown type" errors downstream.
        let src = "\
val scanRoutes = (q: AnyVal) =>
  q.foo(x =>
    var bp = -1
    val z = +
    bp
  )

export type Foo = { String: Int32 }
val use = (x: Foo) => x
";
        let mut lexer = Lexer::new(src, 0);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let module = parser.parse_module();
        // The real syntax error is reported.
        assert!(!parser.diagnostics.is_empty(), "expected a syntax error diagnostic");
        // The declaration after the broken construct is still parsed (recovery worked).
        let has_foo = module
            .statements
            .iter()
            .any(|s| matches!(s, crate::ast::Stmt::TypeDecl { name, .. } if name == "Foo"));
        assert!(
            has_foo,
            "expected `type Foo` after the broken construct to be parsed; got {} statements",
            module.statements.len()
        );
    }
}

#[cfg(test)]
mod grouped_type_tests {
    use super::*;
    use lin_lex::Lexer;

    fn parse(source: &str) -> (Vec<Diagnostic>, crate::ast::Module) {
        let mut lexer = Lexer::new(source, 0);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let module = parser.parse_module();
        (parser.diagnostics, module)
    }

    /// `(T | U)[]` — a parenthesized union with a postfix `[]` array suffix. The pre-fix parser
    /// treated `( ... )` in type position as a function-param list and demanded `=>`, so this
    /// failed with "expected Arrow, got LBracket". It must now parse as `Array(Union(..))`.
    #[test]
    fn parenthesized_union_array_parses() {
        let (diags, _m) = parse("type G = (String | Null)[]\n");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// A grouped type with a postfix `[]` inside a record field type — the std/regex `Match`
    /// shape that motivated the fix.
    #[test]
    fn grouped_union_array_in_record_field_parses() {
        let src = "type Match = { \"groups\": (String | Null)[] }\n";
        let (diags, _m) = parse(src);
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// A grouped type as a function parameter type: `(xs: (String | Null)[]) => Int32`.
    #[test]
    fn grouped_union_array_as_param_parses() {
        let (diags, _m) = parse("val f = (xs: (String | Null)[]): Int32 => 0\n");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// A plain parenthesized single type `(T)` parses as that type (grouping).
    #[test]
    fn grouped_single_type_parses() {
        let (diags, _m) = parse("type G = (Int32)\n");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
    }

    /// A function-type return parses with FULL precedence so a `|` binds to the RETURN:
    /// `(AnyVal) => Int64 | Error` is `(AnyVal) => (Int64 | Error)` (a callable returning a
    /// union), NOT the non-callable `((AnyVal) => Int64) | Error` that single-leaf return
    /// precedence produced. Counterpart to the grouped-type tests: the discriminator is
    /// whether `=>` follows the `)`.
    #[test]
    fn function_type_union_return_binds_to_return() {
        use crate::ast::TypeExpr;
        let (diags, m) = parse("type F = (Json) => Int64 | Error\n");
        assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");
        let body = match &m.statements[0] {
            crate::ast::Stmt::TypeDecl { body, .. } => body,
            other => panic!("expected TypeDecl, got {other:?}"),
        };
        match body {
            TypeExpr::Function(params, ret, _) => {
                assert_eq!(params.len(), 1, "expected single param, got {params:?}");
                assert!(
                    matches!(**ret, TypeExpr::Union(..)),
                    "return must be a union bound to the function, got {ret:?}"
                );
            }
            other => panic!(
                "expected Function with a union return, got {other:?} (the union must bind to the return, not wrap the whole function type)"
            ),
        }
    }

    /// A grouped union/array can appear in both return and param position of a function type
    /// without the grouped-type path being disturbed by the union-return fix.
    #[test]
    fn function_type_with_grouped_array_parts_parses() {
        let (d1, _) = parse("type F = () => (String | Null)[]\n");
        assert!(d1.is_empty(), "grouped-array return: {d1:?}");
        let (d2, _) = parse("type F = ((String | Null)[]) => Int32\n");
        assert!(d2.is_empty(), "grouped-array param: {d2:?}");
    }

    /// Regression guard: ordinary function types must STILL parse (the branch we touched).
    #[test]
    fn function_types_still_parse() {
        let (d1, _) = parse("type F = (Int32, String) => Boolean\n");
        assert!(d1.is_empty(), "fn type with 2 params: {d1:?}");
        let (d2, _) = parse("type F = (Int32) => Boolean\n");
        assert!(d2.is_empty(), "fn type with 1 param: {d2:?}");
        let (d3, _) = parse("type F = () => Boolean\n");
        assert!(d3.is_empty(), "zero-arg fn type: {d3:?}");
    }
}

#[cfg(test)]
mod missing_binding_name_tests {
    use super::*;
    use lin_lex::Lexer;

    fn diagnostics_for(source: &str) -> Vec<Diagnostic> {
        let mut lexer = Lexer::new(source, 0);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let _module = parser.parse_module();
        parser.diagnostics
    }

    /// A `val` with no name (`val: T = ...`) must report the missing NAME — not the
    /// misleading downstream "expected Eq, got Ident(..)" the stream-desync used to produce.
    /// And it must be a SINGLE diagnostic (the `: T = value` tail still parses).
    #[test]
    fn val_missing_name_reports_clear_error_no_cascade() {
        let diags = diagnostics_for("val: UInt8 = [1,2,3]\n");
        assert_eq!(diags.len(), 1, "expected exactly one diagnostic, got: {diags:?}");
        assert_eq!(diags[0].message, "missing name for this `val` binding");
        assert!(
            !diags[0].message.contains("expected Eq"),
            "must not surface the old misleading message: {:?}",
            diags[0].message
        );
        assert_eq!(
            diags[0].help.as_deref(),
            Some("a `val` declaration needs a name: `val name: Type = value`")
        );
    }

    /// `export val: T = ...` hits the same path and must get the same clear message.
    #[test]
    fn export_val_missing_name_reports_clear_error() {
        let diags = diagnostics_for("export val: UInt8 = [1,2,3]\n");
        assert_eq!(diags.len(), 1, "expected exactly one diagnostic, got: {diags:?}");
        assert_eq!(diags[0].message, "missing name for this `val` binding");
    }

    /// A `var` with no name must get the same clear, name-focused message (previously it
    /// gave the slightly-better-but-still-confusing "expected identifier, got Colon").
    #[test]
    fn var_missing_name_reports_clear_error_no_cascade() {
        let diags = diagnostics_for("var: UInt8 = 1\n");
        assert_eq!(diags.len(), 1, "expected exactly one diagnostic, got: {diags:?}");
        assert_eq!(diags[0].message, "missing name for this `var` binding");
        assert_eq!(
            diags[0].help.as_deref(),
            Some("a `var` declaration needs a name: `var name: Type = value`")
        );
    }

    #[test]
    fn export_var_missing_name_reports_clear_error() {
        let diags = diagnostics_for("export var: UInt8 = 1\n");
        assert_eq!(diags.len(), 1, "expected exactly one diagnostic, got: {diags:?}");
        assert_eq!(diags[0].message, "missing name for this `var` binding");
    }

    /// A `val`/`var` missing both name AND type (`val = expr`) is also a missing name.
    #[test]
    fn val_missing_name_with_eq_immediately() {
        let diags = diagnostics_for("val = 1\n");
        assert_eq!(diags.len(), 1, "expected exactly one diagnostic, got: {diags:?}");
        assert_eq!(diags[0].message, "missing name for this `val` binding");
    }

    /// Regression: the valid happy path must still parse with ZERO diagnostics.
    #[test]
    fn valid_val_var_still_parse() {
        assert!(
            diagnostics_for("val nums: UInt8 = [1,2,3]\n").is_empty(),
            "valid `val` must not error"
        );
        assert!(
            diagnostics_for("export val nums: UInt8 = [1,2,3]\n").is_empty(),
            "valid `export val` must not error"
        );
        assert!(
            diagnostics_for("var n: UInt8 = 1\n").is_empty(),
            "valid `var` must not error"
        );
        assert!(
            diagnostics_for("export var n: UInt8 = 1\n").is_empty(),
            "valid `export var` must not error"
        );
        // Destructuring binding targets must still work.
        assert!(
            diagnostics_for("val { a, b } = obj\n").is_empty(),
            "valid object-destructuring `val` must not error"
        );
    }
}

#[cfg(test)]
mod bare_key_record_hint_tests {
    use super::*;
    use lin_lex::Lexer;

    fn diagnostics_for(source: &str) -> Vec<Diagnostic> {
        let mut lexer = Lexer::new(source, 0);
        let tokens = lexer.tokenize();
        let mut parser = Parser::new(tokens);
        let _module = parser.parse_module();
        parser.diagnostics
    }

    /// A multi-entry bare-key brace type like `{ a: Foo, b: Bar }` (TypeScript-style record)
    /// should produce EXACTLY ONE diagnostic whose message/help mentions quoting record keys.
    /// It must NOT cascade into multiple "unexpected token" errors.
    #[test]
    fn multi_entry_bare_key_produces_single_clear_diagnostic() {
        let diags = diagnostics_for("type T = { a: Foo, b: Bar }\n");
        assert_eq!(
            diags.len(),
            1,
            "expected exactly 1 diagnostic for multi-entry bare-key type, got: {diags:?}"
        );
        let d = &diags[0];
        // The message or help must mention "index-signature" or "record" and "quote"/"quoted".
        let combined = format!("{} {}", d.message, d.help.as_deref().unwrap_or(""));
        assert!(
            combined.contains("index-signature") || combined.contains("record"),
            "diagnostic must mention 'index-signature' or 'record'; got: {:?}",
            combined
        );
        assert!(
            combined.contains("quote") || combined.contains("quoted"),
            "diagnostic must mention quoting; got: {:?}",
            combined
        );
    }

    /// A multi-line / indented bare-key record also produces exactly one diagnostic.
    #[test]
    fn multi_entry_bare_key_multiline_produces_single_diagnostic() {
        let diags = diagnostics_for("type T = {\n  bestArrivals: Arrivals,\n  k: UInt8\n}\n");
        assert_eq!(
            diags.len(),
            1,
            "expected exactly 1 diagnostic for multiline bare-key type, got: {diags:?}"
        );
    }

    /// A legitimate single-entry index-signature with a conventional type-name key must parse
    /// with NO diagnostics (the comma detection must not trigger here).
    #[test]
    fn single_entry_index_sig_is_not_affected() {
        let diags = diagnostics_for("type M = { StopId: String }\n");
        assert!(
            diags.is_empty(),
            "a valid single-entry index-signature must produce no diagnostics; got: {diags:?}"
        );
    }

    /// A multi-line bare-key record with NO commas (newline-separated only) also produces exactly
    /// one diagnostic with the quoting hint. Regression for the case where the old comma-only
    /// check produced the raw "expected RBrace" error instead of the helpful hint.
    #[test]
    fn multi_entry_bare_key_newline_only_produces_single_diagnostic() {
        let diags = diagnostics_for("type T = {\n  a: UInt32\n  b: UInt8\n}\n");
        assert_eq!(
            diags.len(),
            1,
            "expected exactly 1 diagnostic for newline-only bare-key type, got: {diags:?}"
        );
        let d = &diags[0];
        let combined = format!("{} {}", d.message, d.help.as_deref().unwrap_or(""));
        assert!(
            combined.contains("index-signature"),
            "diagnostic must mention 'index-signature'; got: {:?}",
            combined
        );
        assert!(
            combined.contains("quote") || combined.contains("quoted"),
            "diagnostic must mention quoting; got: {:?}",
            combined
        );
        // Must NOT fall back to the raw "expected RBrace" error.
        assert!(
            !combined.contains("expected RBrace"),
            "diagnostic must not contain raw 'expected RBrace'; got: {:?}",
            combined
        );
    }

    /// A quoted-key record type must be completely unaffected.
    #[test]
    fn quoted_key_record_is_not_affected() {
        let diags = diagnostics_for("type T = { \"a\": Foo, \"b\": Bar }\n");
        assert!(
            diags.is_empty(),
            "a valid quoted-key record type must produce no diagnostics; got: {diags:?}"
        );
    }
}

#[cfg(test)]
mod bare_arm_hint_tests {
    use super::*;
    use lin_lex::Lexer;

    /// Help text of the first diagnostic for `source` (parsed with source attached).
    fn first_help(source: &str) -> String {
        let tokens = Lexer::new(source, 0).tokenize();
        let mut parser = Parser::new(tokens).with_source(source);
        let _ = parser.parse_module();
        let d = parser.diagnostics.first().expect("expected a diagnostic");
        assert!(d.message.contains("must start with"), "unexpected message: {}", d.message);
        format!("{:?}", d.help)
    }

    fn hint(lit: &str) -> String {
        first_help(&format!("val r = match x\n  {lit} => 1\n  else => 2\n"))
    }

    #[test]
    fn float_hint_keeps_decimal() {
        assert!(hint("1.0").contains("`is 1.0 =>`"), "{}", hint("1.0"));
    }

    #[test]
    fn suffixed_and_hex_hint_use_source_spelling() {
        assert!(hint("0u8").contains("`is 0u8 =>`"), "{}", hint("0u8"));
        assert!(hint("0xFF").contains("`is 0xFF =>`"), "{}", hint("0xFF"));
    }

    #[test]
    fn string_hint_is_verbatim() {
        let h = hint("\"a$b\"");
        assert!(h.contains("`is \\\"a$b\\\" =>`"), "{h}");
    }

    #[test]
    fn capitalised_ident_hint() {
        assert!(hint("Int").contains("`is Int =>`"), "{}", hint("Int"));
    }

    #[test]
    fn ctor_call_arm_gets_generic_hint() {
        let h = hint("Ok(v)");
        assert!(!h.contains("`is Ok =>`") && h.contains("write `is <pattern>"), "{h}");
    }

    #[test]
    fn no_source_falls_back_to_value_formatting() {
        let src = "val r = match x\n  0 => 1\n  else => 2\n";
        let mut parser = Parser::new(Lexer::new(src, 0).tokenize());
        let _ = parser.parse_module();
        let h = format!("{:?}", parser.diagnostics[0].help);
        assert!(h.contains("`is 0 =>`"), "{h}");
    }

    #[test]
    fn guard_only_arm_hint() {
        let h = first_help("val r = match x\n  when x > 1 => 1\n  else => 2\n");
        assert!(h.contains("else when"), "{h}");
    }

    #[test]
    fn inline_match_bare_arm_reports_arm_error_not_rparen() {
        let src = "val r = (match x\n  is 1 => 10\n  2 => 20\n  else => 0)\n";
        let tokens = Lexer::new(src, 0).tokenize();
        let mut parser = Parser::new(tokens).with_source(src);
        let _ = parser.parse_module();
        let msgs: Vec<_> = parser.diagnostics.iter().map(|d| d.message.clone()).collect();
        assert!(msgs.iter().any(|m| m.contains("must start with")), "{msgs:?}");
        assert!(!msgs.iter().any(|m| m.contains("RParen")), "{msgs:?}");
    }
}

#[cfg(test)]
mod param_list_delimiter_tests {
    use super::*;
    use lin_lex::Lexer;

    fn diags(source: &str) -> Vec<Diagnostic> {
        let tokens = Lexer::new(source, 0).tokenize();
        let mut parser = Parser::new(tokens);
        let _ = parser.parse_module();
        parser.diagnostics
    }

    #[test]
    fn stray_closers_in_param_list_are_parse_errors() {
        for (src, tok) in [
            ("val f = [1, 2].map((_, x]) => x)\n", "']'"),
            ("val f = (a, b}) => a\n", "'}'"),
            ("val f = (a b) => a\n", "identifier"),
        ] {
            let d = diags(src);
            assert!(
                d.iter().any(|d| d.message.contains("in parameter list; expected ',' or ')'") && d.message.contains(tok)),
                "{src:?}: {d:?}"
            );
        }
    }

    #[test]
    fn stray_bracket_span_points_at_bracket() {
        let src = "val f = [1, 2].map((_, x]) => x)\n";
        let d = diags(src);
        let e = d.iter().find(|d| d.message.contains("parameter list")).expect("diag");
        let at = src.find("x]").unwrap() + 1;
        assert_eq!(e.span.start as usize, at, "{e:?}");
    }

    #[test]
    fn valid_param_lists_still_parse() {
        for src in [
            "val f = (a, b) => a\n",
            "val f = (a,\n  b) => a\n",
            "val f = ({ x, y }: P, [a, b]) => a\n",
            "val f = (a: Int32 = 1, b = 2) => a\n",
            "val f = (a, b,) => a\n",
            "val f = [1, 2].map((_, x) => x)\n",
        ] {
            assert!(diags(src).is_empty(), "{src:?}: {:?}", diags(src));
        }
    }
}

#[cfg(test)]
mod inline_if_tests {
    use super::*;
    use lin_lex::Lexer;

    fn else_branch(source: &str) -> Expr {
        let mut parser = Parser::new(Lexer::new(source, 0).tokenize());
        let module = parser.parse_module();
        assert!(parser.diagnostics.is_empty(), "{source:?}: {:?}", parser.diagnostics);
        match module.statements.into_iter().next() {
            Some(Stmt::Val { value: Expr::If { else_branch, .. }, .. }) => *else_branch,
            other => panic!("{source:?}: {other:?}"),
        }
    }

    #[test]
    fn statements_after_an_if_that_opens_an_else_block_stay_in_the_block() {
        for gap in ["\n", "\n    // why\n"] {
            let src = format!("val x = (if a then 1\n  else{gap}    if b then 2\n    3\n)\n");
            match else_branch(&src) {
                Expr::Block(stmts, tail, ..) => {
                    assert!(matches!(stmts.as_slice(), [Stmt::Expr(Expr::If { .. })]), "{src:?}: {stmts:?}");
                    assert!(matches!(*tail, Expr::IntLit(3, ..)), "{src:?}: {tail:?}");
                }
                other => panic!("{src:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn else_if_stays_a_chain() {
        for src in [
            "val x = (if a then 1\n  else if b then 2\n  else 3\n)\n",
            "val x = (if a then 1\n  else\n  if b then 2\n  else 3\n)\n",
        ] {
            assert!(matches!(else_branch(src), Expr::If { .. }), "{src:?}");
        }
    }
}

#[cfg(test)]
mod optional_access_tests {
    use super::*;
    use lin_lex::Lexer;

    fn messages(source: &str) -> Vec<String> {
        let mut parser = Parser::new(Lexer::new(source, 0).tokenize());
        parser.parse_module();
        parser.diagnostics.into_iter().map(|d| d.message).collect()
    }

    /// One diagnostic each, and nothing further from the rest of the line.
    #[test]
    fn optional_chaining_is_reported_once() {
        for (source, written) in [
            ("val n = user?.name\n", "?."),
            ("val n = user?.[\"name\"]\n", "?."),
            ("val n = user?[\"name\"]\n", "?["),
            ("val n = (a[\"x\"]?.length() ?? 0) + 1\n", "?."),
            ("print(params[\"id\"]?.length())\n", "?."),
        ] {
            let found = messages(source);
            assert_eq!(found, [format!("Lin has no `{written}`: bracket access is already null-safe")], "{source:?}");
        }
    }

    #[test]
    fn null_coalescing_is_not_optional_access() {
        assert!(messages("val n = user[\"name\"] ?? [1][0]\n").is_empty());
    }
}
