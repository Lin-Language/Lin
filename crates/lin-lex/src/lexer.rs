use lin_common::{Span, NumSuffix};
use crate::token::{Comment, Token, TokenKind};

pub struct Lexer {
    source: Vec<char>,
    pos: usize,
    file_id: u32,
    indent_stack: Vec<usize>,
    pending_tokens: Vec<Token>,
    at_line_start: bool,
    paren_depth: usize,
    bracket_depth: usize,
    brace_depth: usize,
    interp_depth: Vec<usize>,
    /// `//` line comments captured as they are skipped, on a side channel so the token
    /// stream is byte-identical with or without comments (ADR-048 reversal). Consumed by
    /// the formatter to re-attach comments after a reformat. See `comments()`.
    comments: Vec<Comment>,
}

impl Lexer {
    pub fn new(source: &str, file_id: u32) -> Self {
        Self {
            source: source.chars().collect(),
            pos: 0,
            file_id,
            indent_stack: vec![0],
            pending_tokens: Vec::new(),
            at_line_start: true,
            paren_depth: 0,
            bracket_depth: 0,
            brace_depth: 0,
            interp_depth: Vec::new(),
            comments: Vec::new(),
        }
    }

    /// The `//` line comments captured during tokenization, in source order. Empty until
    /// `tokenize()` (or another lexing entry point) has run. Used by the formatter to
    /// re-attach comments to the reformatted output.
    pub fn comments(&self) -> &[Comment] {
        &self.comments
    }

    pub fn tokenize(&mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        loop {
            let tok = self.next_token();
            let is_eof = tok.kind == TokenKind::Eof;
            tokens.push(tok);
            if is_eof {
                break;
            }
        }
        // Mark each token whose preceding gap (since the previous token ended) contains a
        // source newline. Explicit `Newline` tokens already signal line breaks at the top
        // level; this additionally surfaces breaks that were suppressed inside `()`/`[]`/`{}`
        // (ADR-001), which the parser needs to keep a line-leading `[`/`(` from gluing onto the
        // previous expression as an index/call. Spans are char offsets into `source`.
        let mut prev_end = 0usize;
        for tok in tokens.iter_mut() {
            let start = tok.span.start as usize;
            if start > prev_end
                && self.source[prev_end..start.min(self.source.len())]
                    .iter()
                    .any(|&c| c == '\n')
            {
                tok.newline_before = true;
            }
            // A synthetic Indent/Dedent/Newline token must not hide the line break before the next token: it
            // would otherwise end where (or after) the break sits.
            if !matches!(tok.kind, TokenKind::Indent | TokenKind::Dedent | TokenKind::Newline) {
                prev_end = prev_end.max(tok.span.end as usize);
            }
        }
        self.fill_columns(&mut tokens);
        self.fill_comment_columns(&mut tokens);
        tokens
    }

    /// Fill each token's 1-based source `column` (number of chars from the line start, +1) by
    /// scanning back from the token's `span.start` to the previous `\n`. Spans are char offsets
    /// into `self.source`. Used for the main token stream and for interp sub-streams. Purely
    /// additive — it sets `column` only and never alters the stream shape.
    fn fill_columns(&self, tokens: &mut [Token]) {
        for tok in tokens.iter_mut() {
            let s = (tok.span.start as usize).min(self.source.len());
            let mut line_start = s;
            while line_start > 0 && self.source[line_start - 1] != '\n' {
                line_start -= 1;
            }
            tok.column = (s - line_start) as u32 + 1;
        }
    }

    fn fill_comment_columns(&self, tokens: &mut [Token]) {
        let mut comments = self.comments.iter().peekable();
        for tok in tokens.iter_mut() {
            if matches!(tok.kind, TokenKind::Indent | TokenKind::Dedent | TokenKind::Newline) {
                continue;
            }
            while let Some(comment) = comments.next_if(|c| c.span.start < tok.span.start) {
                if comment.own_line {
                    let start = (comment.span.start as usize).min(self.source.len());
                    let column = self.source[..start].iter().rev().take_while(|&&c| c != '\n').count() + 1;
                    if column as u32 >= tok.comment_column {
                        tok.comment_column = column as u32;
                        tok.comment_end = comment.span.end;
                    }
                }
            }
        }
    }

    fn next_token(&mut self) -> Token {
        if let Some(tok) = self.pending_tokens.pop() {
            return tok;
        }

        if self.at_line_start {
            self.at_line_start = false;
            if !self.inside_balanced() {
                self.handle_indentation();
                if let Some(tok) = self.pending_tokens.pop() {
                    return tok;
                }
            }
        }

        self.skip_spaces();

        if self.pos >= self.source.len() {
            self.emit_dedents_to(0);
            if let Some(tok) = self.pending_tokens.pop() {
                return tok;
            }
            return Token::new(TokenKind::Eof, self.span(self.pos, self.pos));
        }

        let ch = self.source[self.pos];

        if ch == '/' && self.peek_at(1) == Some('/') {
            self.skip_line_comment();
            return self.next_token();
        }

        if ch == '\n' {
            self.pos += 1;
            self.at_line_start = true;
            if self.inside_balanced() {
                return self.next_token();
            }
            return Token::new(TokenKind::Newline, self.span(self.pos - 1, self.pos));
        }

        if ch == '\r' {
            self.pos += 1;
            return self.next_token();
        }

        if ch == '"' {
            return self.lex_string();
        }

        if ch.is_ascii_digit() || (ch == '0' && matches!(self.peek_at(1), Some('x') | Some('b') | Some('o'))) {
            return self.lex_number();
        }

        if ch == '-' && self.is_negative_literal() && !self.is_wide_negative_decimal() {
            return self.lex_number();
        }

        if ch.is_alphabetic() || ch == '_' {
            return self.lex_ident_or_keyword();
        }

        self.lex_punctuation()
    }

    fn inside_balanced(&self) -> bool {
        self.paren_depth > 0 || self.bracket_depth > 0 || self.brace_depth > 0 || !self.interp_depth.is_empty()
    }

    fn handle_indentation(&mut self) {
        let mut indent = 0;
        while self.pos < self.source.len() {
            match self.source[self.pos] {
                ' ' => { indent += 1; self.pos += 1; }
                '\n' => {
                    indent = 0;
                    self.pos += 1;
                }
                '\r' => { self.pos += 1; }
                '/' if self.peek_at(1) == Some('/') => {
                    self.skip_line_comment();
                    indent = 0;
                }
                _ => break,
            }
        }

        if self.pos >= self.source.len() {
            return;
        }

        let ch = self.source[self.pos];
        if ch == '&' && self.peek_at(1) == Some('&') {
            return;
        }
        if ch == '|' && self.peek_at(1) == Some('|') {
            return;
        }
        // A line beginning with `??` is a null-coalescing continuation of the previous expression
        // (ADR-005), exactly like a `&&`/`||` continuation line above. Suppress INDENT/DEDENT so the
        // `??` glues to the previous logical line instead of opening a block.
        if ch == '?' && self.peek_at(1) == Some('?') {
            return;
        }
        // A line beginning with `.method` is a dot-chain continuation of the previous
        // expression, not a new block (spec §2.2; mirrors the `&&`/`||` suppression above
        // and ADR-001). Suppressing INDENT/DEDENT here keeps the enclosing block's
        // indentation accounting balanced when the chain is bound to a `val` inside a
        // function body (the postfix loop still chains via skip_newlines_and_indent).
        // Restricted to `.` followed by an identifier char so the range/spread `...`
        // token is unaffected.
        if ch == '.' && self.peek_at(1).is_some_and(|c| c.is_alphabetic() || c == '_') {
            return;
        }

        let current = *self.indent_stack.last().unwrap();
        if indent > current {
            self.indent_stack.push(indent);
            self.pending_tokens.insert(0, Token::new(TokenKind::Indent, self.span(self.pos, self.pos)));
        } else if indent < current {
            self.emit_dedents_to(indent);
        }
    }

    fn emit_dedents_to(&mut self, target: usize) {
        while *self.indent_stack.last().unwrap() > target {
            self.indent_stack.pop();
            self.pending_tokens.insert(0, Token::new(TokenKind::Dedent, self.span(self.pos, self.pos)));
        }
    }

    fn skip_spaces(&mut self) {
        while self.pos < self.source.len() && self.source[self.pos] == ' ' {
            self.pos += 1;
        }
    }

    fn skip_line_comment(&mut self) {
        let start = self.pos;
        // Char advance is identical to the original discard-only loop, so the token stream
        // is byte-identical with or without the recording.
        while self.pos < self.source.len() && self.source[self.pos] != '\n' {
            self.pos += 1;
        }
        // Right-trim trailing whitespace from the captured text (canonicalization for
        // idempotency: `//x   ` → `//x`). The span still covers the original, untrimmed run.
        let raw: String = self.source[start..self.pos].iter().collect();
        let text = raw.trim_end().to_string();
        // `own_line` iff only whitespace precedes `start` on this line: scan back over spaces
        // and tabs; true if we reach index 0 or a newline.
        let mut own_line = true;
        let mut i = start;
        while i > 0 {
            match self.source[i - 1] {
                ' ' | '\t' => i -= 1,
                '\n' => break,
                _ => {
                    own_line = false;
                    break;
                }
            }
        }
        self.comments.push(Comment {
            span: self.span(start, self.pos),
            text,
            own_line,
        });
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.source.get(self.pos + offset).copied()
    }

    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.file_id, start as u32, end as u32)
    }

    /// A `-` followed by a plain decimal integer whose magnitude is above `2^31` but fits `i64`
    /// (`-5000000000`) is NOT folded into one negative literal: the checker types the literal as the
    /// unary-negation form `0 - 5000000000` (an `Int64`). Folded, its negative bit pattern would be
    /// indistinguishable from a decimal above `i64::MAX` (which defaults to `UInt64`). `-2147483648`
    /// and below, radix/float literals, and `i64::MIN`'s magnitude keep the folded form. A magnitude
    /// above `i64::MIN`'s is not folded either, so its overflow is not mistaken for a smaller negative
    /// literal.
    fn is_wide_negative_decimal(&self) -> bool {
        let mut i = self.pos + 1;
        if i + 1 < self.source.len() && self.source[i] == '0'
            && matches!(self.source[i + 1], 'x' | 'X' | 'b' | 'B' | 'o' | 'O')
        {
            return false;
        }
        let mut mag: u128 = 0;
        while i < self.source.len() && (self.source[i].is_ascii_digit() || self.source[i] == '_') {
            if let Some(d) = self.source[i].to_digit(10) {
                mag = mag.saturating_mul(10).saturating_add(d as u128);
            }
            i += 1;
        }
        // A fractional part or exponent makes it a float literal.
        if i < self.source.len() {
            let c = self.source[i];
            if (c == '.' && i + 1 < self.source.len() && self.source[i + 1].is_ascii_digit()) || c == 'e' || c == 'E' {
                return false;
            }
        }
        mag > (1u128 << 31) && mag != (1u128 << 63)
    }

    fn is_negative_literal(&self) -> bool {
        if self.source[self.pos] != '-' {
            return false;
        }
        if self.pos + 1 >= self.source.len() || !self.source[self.pos + 1].is_ascii_digit() {
            return false;
        }
        if self.pos == 0 {
            return true;
        }
        let prev = self.source[self.pos - 1];
        // `-` begins a negative literal (not a binary subtraction) when it follows a token that
        // cannot end an expression: an opener `( [`, a separator `, =  :`, or whitespace. After
        // `[` specifically, `-1` is an array element, so `[-1, ...]` must lex like `[ -1, ...]`
        // (otherwise the `0 - 1` Sub it would become types as Int32 and can't narrow to e.g.
        // Int8[]).
        matches!(prev, '(' | '[' | ',' | '=' | ':' | ' ')
    }

    fn lex_string(&mut self) -> Token {
        let start = self.pos;
        self.pos += 1; // skip opening "
        let mut current_lit = String::new();
        let mut parts: Vec<crate::token::InterpPart> = Vec::new();
        let mut has_interp = false;
        // First invalid escape seen in this literal (spec 2.5.1); reported via `InvalidString`.
        let mut bad_escape: Option<String> = None;

        while self.pos < self.source.len() && self.source[self.pos] != '"' {
            if self.source[self.pos] == '\\' {
                self.pos += 1;
                if self.pos < self.source.len() {
                    match self.source[self.pos] {
                        'n' => current_lit.push('\n'),
                        'r' => current_lit.push('\r'),
                        't' => current_lit.push('\t'),
                        '0' => current_lit.push('\0'),
                        '"' => current_lit.push('"'),
                        '\\' => current_lit.push('\\'),
                        '$' => current_lit.push('$'),
                        'u' => {
                            self.pos += 1; // skip u
                            if self.pos < self.source.len() && self.source[self.pos] == '{' {
                                self.pos += 1;
                                let mut hex = String::new();
                                while self.pos < self.source.len()
                                    && !matches!(self.source[self.pos], '}' | '"' | '\n')
                                {
                                    hex.push(self.source[self.pos]);
                                    self.pos += 1;
                                }
                                if self.pos < self.source.len() && self.source[self.pos] == '}' {
                                    self.pos += 1; // skip }
                                    let well_formed = !hex.is_empty()
                                        && hex.len() <= 6
                                        && hex.chars().all(|c| c.is_ascii_hexdigit());
                                    let ch = u32::from_str_radix(&hex, 16)
                                        .ok()
                                        .filter(|_| well_formed)
                                        .and_then(char::from_u32);
                                    match ch {
                                        Some(c) => current_lit.push(c),
                                        None => {
                                            bad_escape.get_or_insert_with(|| {
                                                format!(
                                                    "invalid unicode escape `\\u{{{hex}}}`: expected 1-6 hex digits naming a Unicode scalar value (at most 10FFFF, not a surrogate)"
                                                )
                                            });
                                        }
                                    }
                                } else {
                                    bad_escape.get_or_insert_with(|| {
                                        "unterminated unicode escape: expected `\\u{HHHH}` with a closing `}`".to_string()
                                    });
                                }
                            } else {
                                bad_escape.get_or_insert_with(|| {
                                    "invalid unicode escape: expected `\\u{HHHH}` (1-6 hex digits in braces)".to_string()
                                });
                            }
                            continue;
                        }
                        c => {
                            bad_escape.get_or_insert_with(|| {
                                format!(
                                    "unknown escape sequence `\\{c}` (valid escapes: `\\\"` `\\\\` `\\n` `\\r` `\\t` `\\0` `\\$` `\\u{{HHHH}}`)"
                                )
                            });
                        }
                    }
                    self.pos += 1;
                }
            } else if self.source[self.pos] == '$' && self.peek_at(1) == Some('{') {
                has_interp = true;
                if !current_lit.is_empty() {
                    parts.push(crate::token::InterpPart::Literal(std::mem::take(&mut current_lit)));
                }
                self.pos += 2; // skip ${

                // Lex tokens until matching }
                let mut expr_tokens = Vec::new();
                let mut depth = 1;
                while self.pos < self.source.len() && depth > 0 {
                    self.skip_spaces();
                    if self.pos >= self.source.len() {
                        break;
                    }
                    if self.source[self.pos] == '}' {
                        depth -= 1;
                        if depth == 0 {
                            self.pos += 1;
                            break;
                        }
                    }
                    if self.source[self.pos] == '{' {
                        depth += 1;
                    }
                    let inner_tok = match self.lex_signed_minimum(&expr_tokens) {
                        Some(token) => token,
                        None => self.lex_inner_token(),
                    };
                    expr_tokens.push(inner_tok);
                }
                // Add EOF to expr tokens so parser knows when to stop
                expr_tokens.push(Token::new(TokenKind::Eof, self.span(self.pos, self.pos)));
                // Interp sub-streams are lexed directly (not via the main `tokenize` post-pass),
                // so fill in their 1-based source columns here. The offside-rule parsers
                // (inline `if`/`else` branches) consult `column`; without this they'd all read
                // as 0 and a branch block would break immediately.
                self.fill_columns(&mut expr_tokens);
                parts.push(crate::token::InterpPart::Expr(expr_tokens));
            } else {
                current_lit.push(self.source[self.pos]);
                self.pos += 1;
            }
        }

        if self.pos < self.source.len() {
            self.pos += 1; // skip closing "
        }

        if let Some(msg) = bad_escape {
            Token::new(TokenKind::InvalidString(msg), self.span(start, self.pos))
        } else if has_interp {
            if !current_lit.is_empty() {
                parts.push(crate::token::InterpPart::Literal(current_lit));
            }
            Token::new(TokenKind::InterpString(parts), self.span(start, self.pos))
        } else {
            Token::new(TokenKind::StringLit(current_lit), self.span(start, self.pos))
        }
    }

    /// Inside `${ }` a minus is not folded into the literal after it, which leaves the smallest
    /// value of a signed type (`-128i8`) as the negation of a number the type cannot hold. Where no
    /// expression precedes it, fold that one.
    fn lex_signed_minimum(&mut self, before: &[Token]) -> Option<Token> {
        let follows_expression = before.last().is_some_and(|t| {
            matches!(
                t.kind,
                TokenKind::Ident(_) | TokenKind::IntLit(..) | TokenKind::FloatLit(..) | TokenKind::StringLit(_)
                    | TokenKind::InterpString(_) | TokenKind::True | TokenKind::False | TokenKind::Null
                    | TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace
            )
        });
        if follows_expression || self.source[self.pos] != '-' || !self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
            return None;
        }
        let mark = self.pos;
        let token = self.lex_number();
        let minimum = matches!(token.kind, TokenKind::IntLit(v, Some(suffix))
            if suffix.int_range().is_some_and(|(_, lo, _)| lo < 0 && i128::from(v) == lo));
        if minimum {
            return Some(token);
        }
        self.pos = mark;
        None
    }

    fn lex_inner_token(&mut self) -> Token {
        self.skip_spaces();
        if self.pos >= self.source.len() {
            return Token::new(TokenKind::Eof, self.span(self.pos, self.pos));
        }

        let ch = self.source[self.pos];

        if ch == '"' {
            return self.lex_string();
        }
        if ch.is_ascii_digit() {
            return self.lex_number();
        }
        if ch.is_alphabetic() || ch == '_' {
            return self.lex_ident_or_keyword();
        }
        self.lex_punctuation()
    }

    fn lex_number(&mut self) -> Token {
        let start = self.pos;
        let negative = self.source[self.pos] == '-';
        if negative {
            self.pos += 1;
        }

        let mut is_float = false;

        if self.source[self.pos] == '0' && self.pos + 1 < self.source.len() {
            match self.source[self.pos + 1] {
                'x' | 'X' => return self.lex_radix(start, negative, 16),
                'b' | 'B' => return self.lex_radix(start, negative, 2),
                'o' | 'O' => return self.lex_radix(start, negative, 8),
                _ => {}
            }
        }

        let mut num_str = String::new();
        while self.pos < self.source.len() && (self.source[self.pos].is_ascii_digit() || self.source[self.pos] == '_') {
            if self.source[self.pos] != '_' {
                num_str.push(self.source[self.pos]);
            }
            self.pos += 1;
        }

        if self.pos < self.source.len() && self.source[self.pos] == '.' && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
            is_float = true;
            num_str.push('.');
            self.pos += 1;
            while self.pos < self.source.len() && (self.source[self.pos].is_ascii_digit() || self.source[self.pos] == '_') {
                if self.source[self.pos] != '_' {
                    num_str.push(self.source[self.pos]);
                }
                self.pos += 1;
            }
        }

        if self.pos < self.source.len() && (self.source[self.pos] == 'e' || self.source[self.pos] == 'E') {
            is_float = true;
            num_str.push('e');
            self.pos += 1;
            if self.pos < self.source.len() && (self.source[self.pos] == '+' || self.source[self.pos] == '-') {
                num_str.push(self.source[self.pos]);
                self.pos += 1;
            }
            while self.pos < self.source.len() && self.source[self.pos].is_ascii_digit() {
                num_str.push(self.source[self.pos]);
                self.pos += 1;
            }
        }

        // Capture a type suffix (i8, u32, f32, etc.). It begins with i/u/f followed by digits.
        // The suffix is parsed into a NumSuffix and carried on the token so the checker can pin
        // the literal's type (spec §2.6); an unrecognised suffix is ignored (kept as None).
        let mut suffix_str = String::new();
        if self.pos < self.source.len() {
            let c = self.source[self.pos];
            if c == 'i' || c == 'u' || c == 'f' {
                suffix_str.push(c);
                self.pos += 1;
                while self.pos < self.source.len() && self.source[self.pos].is_ascii_digit() {
                    suffix_str.push(self.source[self.pos]);
                    self.pos += 1;
                }
            }
        }
        let suffix = NumSuffix::parse(&suffix_str);
        // A float suffix (or a decimal point/exponent) makes this a float literal even if the
        // mantissa had no '.', e.g. `42f32`.
        if suffix.map(|s| s.is_float()).unwrap_or(false) {
            is_float = true;
        }

        if is_float {
            let val: f64 = num_str.parse().unwrap_or(f64::INFINITY);
            let single = suffix == Some(NumSuffix::F32);
            if val.is_infinite() || (single && (val as f32).is_infinite()) {
                let ty = if single { "Float32" } else { "Float64" };
                return self.bad_number(start, |text| format!("float literal {text} is too large for type {ty}"));
            }
            let val = if negative { -val } else { val };
            Token::new(TokenKind::FloatLit(val, suffix), self.span(start, self.pos))
        } else {
            self.int_token(start, negative, num_str.parse().ok(), suffix)
        }
    }

    fn bad_number(&self, start: usize, message: impl FnOnce(&str) -> String) -> Token {
        let text: String = self.source[start..self.pos].iter().collect();
        Token::new(TokenKind::InvalidNumber(message(&text)), self.span(start, self.pos))
    }

    /// An integer literal of `magnitude` (`None` when above `u64::MAX`). The token holds the value's
    /// 64 bits. A literal above `i64::MAX` is a `UInt64`, so it is given that suffix, which keeps its
    /// bits from being read as a negative number.
    fn int_token(&self, start: usize, negative: bool, magnitude: Option<u64>, mut suffix: Option<NumSuffix>) -> Token {
        let Some(magnitude) = magnitude else {
            return self.bad_number(start, |text| {
                format!("integer literal {text} is too large: the largest integer is {} (UInt64)", u64::MAX)
            });
        };
        let value = if negative { -i128::from(magnitude) } else { i128::from(magnitude) };
        match suffix.and_then(NumSuffix::int_range) {
            Some((name, lo, hi)) => {
                // `-5u64` is the `UInt64` with the bits of -5, as far down as `Int64` goes.
                let lowest = if suffix == Some(NumSuffix::U64) { i64::MIN.into() } else { lo };
                if value < lowest || value > hi {
                    return self.bad_number(start, |text| {
                        format!("literal {text} is out of range for type {name} ({lo} to {hi})")
                    });
                }
            }
            None => {
                if value < i128::from(i64::MIN) {
                    return self.bad_number(start, |text| {
                        format!("literal {text} is out of range for type Int64 ({} to {})", i64::MIN, i64::MAX)
                    });
                }
                if value > i128::from(i64::MAX) {
                    suffix = Some(NumSuffix::U64);
                }
            }
        }
        Token::new(TokenKind::IntLit(value as i64, suffix), self.span(start, self.pos))
    }

    /// The rest of a hex, binary or octal literal, after its prefix.
    fn lex_radix(&mut self, start: usize, negative: bool, radix: u32) -> Token {
        self.pos += 2;
        let mut digits = String::new();
        while self.pos < self.source.len() && (self.source[self.pos].is_digit(radix) || self.source[self.pos] == '_') {
            if self.source[self.pos] != '_' {
                digits.push(self.source[self.pos]);
            }
            self.pos += 1;
        }
        if digits.is_empty() {
            return self.bad_number(start, |text| format!("integer literal {text} has no digits"));
        }
        let magnitude = u64::from_str_radix(&digits, radix).ok();
        let suffix = self.lex_int_suffix();
        self.int_token(start, negative, magnitude, suffix)
    }

    /// Consume an integer type suffix (i8/u32/...) following a hex/binary/octal literal, if
    /// present, and parse it into a NumSuffix. A float suffix is not valid on these forms and
    /// is left unconsumed (it would lex as a following identifier — an error downstream).
    fn lex_int_suffix(&mut self) -> Option<NumSuffix> {
        if self.pos >= self.source.len() {
            return None;
        }
        let c = self.source[self.pos];
        if c != 'i' && c != 'u' {
            return None;
        }
        let mark = self.pos;
        let mut s = String::new();
        s.push(c);
        self.pos += 1;
        while self.pos < self.source.len() && self.source[self.pos].is_ascii_digit() {
            s.push(self.source[self.pos]);
            self.pos += 1;
        }
        match NumSuffix::parse(&s) {
            Some(suf) => Some(suf),
            None => {
                // Not a real suffix — rewind so it lexes as whatever follows.
                self.pos = mark;
                None
            }
        }
    }

    fn lex_ident_or_keyword(&mut self) -> Token {
        let start = self.pos;
        while self.pos < self.source.len() && (self.source[self.pos].is_alphanumeric() || self.source[self.pos] == '_') {
            self.pos += 1;
        }
        let word: String = self.source[start..self.pos].iter().collect();
        let span = self.span(start, self.pos);
        let kind = match word.as_str() {
            "val" => TokenKind::Val,
            "var" => TokenKind::Var,
            "type" => TokenKind::Type,
            "export" => TokenKind::Export,
            "if" => TokenKind::If,
            "then" => TokenKind::Then,
            "else" => TokenKind::Else,
            "match" => TokenKind::Match,
            "is" => TokenKind::Is,
            "has" => TokenKind::Has,
            "when" => TokenKind::When,
            "import" => TokenKind::Import,
            // `from` is a CONTEXTUAL keyword: it is only meaningful as the separator
            // in an import statement (`import { ... } from "..."`), which the parser
            // matches as the contextual identifier "from". Everywhere else it is an
            // ordinary identifier (parameter/variable/field/function name).
            "as" => TokenKind::As,
            "foreign" => TokenKind::Foreign,
            "return" => TokenKind::Return,
            "true" => TokenKind::True,
            "false" => TokenKind::False,
            "null" => TokenKind::Null,
            _ => TokenKind::Ident(word),
        };
        Token::new(kind, span)
    }

    fn lex_punctuation(&mut self) -> Token {
        let start = self.pos;
        let ch = self.source[self.pos];
        self.pos += 1;

        let kind = match ch {
            '(' => { self.paren_depth += 1; TokenKind::LParen }
            ')' => { self.paren_depth = self.paren_depth.saturating_sub(1); TokenKind::RParen }
            '{' => { self.brace_depth += 1; TokenKind::LBrace }
            '}' => { self.brace_depth = self.brace_depth.saturating_sub(1); TokenKind::RBrace }
            '[' => { self.bracket_depth += 1; TokenKind::LBracket }
            ']' => { self.bracket_depth = self.bracket_depth.saturating_sub(1); TokenKind::RBracket }
            ',' => TokenKind::Comma,
            ':' => TokenKind::Colon,
            ';' => TokenKind::Semicolon,
            '.' => {
                if self.pos + 1 < self.source.len() && self.source[self.pos] == '.' && self.source[self.pos + 1] == '.' {
                    self.pos += 2;
                    TokenKind::DotDotDot
                } else {
                    TokenKind::Dot
                }
            }
            '+' => TokenKind::Plus,
            '-' => TokenKind::Minus,
            '*' => TokenKind::Star,
            '/' => TokenKind::Slash,
            '%' => TokenKind::Percent,
            '=' => {
                if self.pos < self.source.len() && self.source[self.pos] == '>' {
                    self.pos += 1;
                    TokenKind::Arrow
                } else if self.pos < self.source.len() && self.source[self.pos] == '=' {
                    self.pos += 1;
                    TokenKind::EqEq
                } else {
                    TokenKind::Eq
                }
            }
            '!' => {
                if self.pos < self.source.len() && self.source[self.pos] == '=' {
                    self.pos += 1;
                    TokenKind::NotEq
                } else {
                    TokenKind::Bang
                }
            }
            '<' => {
                if self.pos < self.source.len() && self.source[self.pos] == '=' {
                    self.pos += 1;
                    TokenKind::LtEq
                } else {
                    TokenKind::Lt
                }
            }
            '>' => {
                if self.pos < self.source.len() && self.source[self.pos] == '=' {
                    self.pos += 1;
                    TokenKind::GtEq
                } else {
                    TokenKind::Gt
                }
            }
            '&' => {
                if self.pos < self.source.len() && self.source[self.pos] == '&' {
                    self.pos += 1;
                    TokenKind::And
                } else {
                    TokenKind::Amp
                }
            }
            '|' => {
                if self.pos < self.source.len() && self.source[self.pos] == '|' {
                    self.pos += 1;
                    TokenKind::Or
                } else {
                    TokenKind::Pipe
                }
            }
            '^' => TokenKind::Caret,
            '~' => TokenKind::Tilde,
            '?' if self.pos < self.source.len() && self.source[self.pos] == '?' => {
                // `??` null-coalescing (ADR-005). A lone `?` is left to the Ident catch-all
                // below so it stays an unknown-character lex error exactly as today.
                self.pos += 1;
                TokenKind::QuestionQuestion
            }
            _ => TokenKind::Ident(ch.to_string()),
        };
        Token::new(kind, self.span(start, self.pos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(src: &str) -> Vec<Token> {
        Lexer::new(src, 0).tokenize()
    }

    #[test]
    fn comments_do_not_alter_token_stream() {
        // Prove the token stream is byte-identical with vs without comments. We strip the
        // comment text from each line while PRESERVING line structure (an own-line comment
        // becomes a blank line, a trailing comment is dropped leaving the code). Blank lines
        // produce no tokens, so kinds AND spans AND newline_before must all match.
        let with_comments = "\
val x = 1 // trailing
// own-line comment
val y = 2
";
        // Line-structure-preserving removal of comment text only.
        let stripped: String = {
            let mut out = String::new();
            for line in with_comments.split_inclusive('\n') {
                let body = line.trim_end_matches('\n');
                if let Some(idx) = body.find("//") {
                    // Keep code before the comment, trimming the now-trailing space so the
                    // remaining code is positioned exactly as the lexer would see it (the
                    // lexer's skip_spaces would skip that space anyway, but trimming keeps
                    // the token spans aligned for the same-line code).
                    out.push_str(body[..idx].trim_end());
                } else {
                    out.push_str(body);
                }
                if line.ends_with('\n') {
                    out.push('\n');
                }
            }
            out
        };

        let a = tokens(with_comments);
        let b = tokens(&stripped);
        let kinds_a: Vec<_> = a.iter().map(|t| &t.kind).collect();
        let kinds_b: Vec<_> = b.iter().map(|t| &t.kind).collect();
        assert_eq!(kinds_a, kinds_b, "token kinds must match with/without comments");
        assert_eq!(a.len(), b.len(), "token count must match");
        for (ta, tb) in a.iter().zip(b.iter()) {
            assert_eq!(ta.newline_before, tb.newline_before, "newline_before must match");
        }
        // Absolute spans necessarily differ (comment text occupies source columns/lines),
        // but the relative SHAPE must be identical: each token's span LENGTH matches its
        // comment-free counterpart, proving the lexer consumed exactly the same code chars.
        for (ta, tb) in a.iter().zip(b.iter()) {
            assert_eq!(
                ta.span.end - ta.span.start,
                tb.span.end - tb.span.start,
                "span length must match for {:?}",
                ta.kind
            );
        }
    }

    #[test]
    fn column_is_one_based_and_indent_aware() {
        // `  val x = 1` — `val` is indented two spaces, so column 3. The newline keeps the
        // first token of the next line at its own indent column.
        let src = "val a = 1\n    val b = 2\n";
        let toks = tokens(src);
        // First token `val` is at column 1.
        assert_eq!(toks[0].kind, TokenKind::Val);
        assert_eq!(toks[0].column, 1);
        // Find the second `val` (after the indent of 4 spaces) — column = indent + 1 = 5.
        let second_val = toks
            .iter()
            .filter(|t| t.kind == TokenKind::Val)
            .nth(1)
            .expect("second val");
        assert_eq!(second_val.column, 5);
    }

    #[test]
    fn column_does_not_change_token_kinds() {
        // Adding the column field is purely additive: the kind stream is unchanged for a
        // sample that exercises indentation, parens, and a multiline literal.
        let src = "\
val f = (x) =>
  if x then
    1
  else
    2
val obj = {
  a: 1,
  b: 2,
}
";
        let toks = tokens(src);
        // Sanity: columns are all >= 1 and the kinds are the expected sequence start.
        assert!(toks.iter().all(|t| t.column >= 1));
        assert_eq!(toks[0].kind, TokenKind::Val);
    }

    #[test]
    fn comments_are_captured_with_own_line_flag() {
        let src = "\
// leading own-line
val x = 1 // trailing after code
val y = 2
";
        let mut lexer = Lexer::new(src, 0);
        let _ = lexer.tokenize();
        let comments = lexer.comments();
        assert_eq!(comments.len(), 2);

        assert_eq!(comments[0].text, "// leading own-line");
        assert!(comments[0].own_line);

        assert_eq!(comments[1].text, "// trailing after code");
        assert!(!comments[1].own_line);
    }

    #[test]
    fn comment_text_is_right_trimmed() {
        let src = "val x = 1 // note   \n";
        let mut lexer = Lexer::new(src, 0);
        let _ = lexer.tokenize();
        let comments = lexer.comments();
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].text, "// note");
        assert!(!comments[0].own_line);
    }

    #[test]
    fn indented_own_line_comment_is_own_line() {
        let src = "val f = x =>\n    // body comment\n    x\n";
        let mut lexer = Lexer::new(src, 0);
        let _ = lexer.tokenize();
        let comments = lexer.comments();
        assert_eq!(comments.len(), 1);
        // Indentation precedes `//` and is consumed before capture, so text starts at `//`.
        assert_eq!(comments[0].text, "// body comment");
        assert!(comments[0].own_line);
    }

    #[test]
    fn double_question_is_one_token() {
        // `??` lexes as a single QuestionQuestion (ADR-005), distinct from two unknown `?` chars.
        let toks = tokens("a ?? b");
        let kinds: Vec<_> = toks.iter().map(|t| &t.kind).collect();
        assert!(
            kinds.contains(&&TokenKind::QuestionQuestion),
            "expected a QuestionQuestion token, got {:?}",
            kinds
        );
        // The `??` token spans exactly two source chars.
        let qq = toks.iter().find(|t| t.kind == TokenKind::QuestionQuestion).unwrap();
        assert_eq!(qq.span.end - qq.span.start, 2);
    }

    #[test]
    fn single_question_is_not_double_question() {
        // A lone `?` must NOT produce a QuestionQuestion token (it stays the unknown-char Ident
        // catch-all, an error the parser reports — no bare `?` operator exists; ADR-005).
        let toks = tokens("a ? b");
        assert!(
            !toks.iter().any(|t| t.kind == TokenKind::QuestionQuestion),
            "a single `?` must not lex as `??`"
        );
    }

    #[test]
    fn i64_min_literal_does_not_panic() {
        // -9223372036854775808 is i64::MIN. Its magnitude (9223372036854775808) overflows i64,
        // so the u64 fallback path stores the two's-complement bit pattern as i64::MIN.
        // wrapping_neg(i64::MIN) == i64::MIN, which is the correct result. A plain `-val`
        // here would panic in debug builds.
        let toks = tokens("-9223372036854775808");
        let lit = toks.iter().find(|t| matches!(t.kind, TokenKind::IntLit(_, _)));
        assert!(lit.is_some(), "expected an IntLit token");
        if let TokenKind::IntLit(v, _) = lit.unwrap().kind {
            assert_eq!(v, i64::MIN, "i64::MIN literal must lex to i64::MIN");
        }
    }
}
