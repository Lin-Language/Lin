//! Indentation errors, for layouts that would be read differently from how they are laid out.
//! Outside brackets the lexer's INDENT/DEDENT tokens carry the structure. Inside `()`/`[]`/`{}`
//! there are none (ADR-001) and blocks are told apart by token columns.

use lin_common::{Diagnostic, Span};
use lin_lex::TokenKind;
use super::Parser;

/// An `if` that has been parsed, for deciding which `if` a later `else` was meant for.
pub(super) struct ClosedIf {
    pub(super) position: usize,
    pub(super) column: u32,
    pub(super) has_else: bool,
}

impl Parser {
    /// Whether this statement has no diagnostic yet, so that a layout error is not a follow-on.
    fn first_error_of_statement(&self) -> bool {
        self.diagnostics.len() == self.error_count_at_stmt_start
    }

    fn layout_error(&mut self, span: Span, message: &str, help: &str) {
        if self.first_error_of_statement() {
            self.diagnostics.push(Diagnostic::error(span, message).with_help(help));
        }
    }

    /// Outside brackets, a statement that starts a line at a column other than its block's has
    /// dedented to the column of no block.
    pub(super) fn check_statement_column(&mut self, block_column: u32) {
        if self.newline_before_current() && self.current_column() != block_column {
            self.layout_error(
                self.current_span(),
                "the indentation of this line matches no block above it",
                "line it up with the statements of the block it belongs to",
            );
        }
    }

    /// An INDENT where the next statement or match arm is expected: report it, then drop it and its
    /// DEDENT so the lines under it parse as part of the block they are in.
    pub(super) fn reject_indent(&mut self) {
        while self.check(TokenKind::Indent) {
            let mut depth = 0usize;
            let close = self.tokens[self.pos..].iter().position(|t| {
                match t.kind {
                    TokenKind::Indent => depth += 1,
                    TokenKind::Dedent => depth -= 1,
                    _ => {}
                }
                depth == 0
            });
            if let Some(offset) = close {
                self.tokens.remove(self.pos + offset);
            }
            self.tokens.remove(self.pos);
            self.layout_error(
                self.current_span(),
                "this line is indented further than the one before it, and nothing there opens a block",
                "line it up with the statement before it",
            );
            self.skip_newlines();
        }
    }

    /// The next token that is not layout, from the cursor on.
    pub(super) fn next_written_token(&self) -> &lin_lex::Token {
        let layout = |kind: &TokenKind| matches!(kind, TokenKind::Indent | TokenKind::Dedent | TokenKind::Newline);
        let rest = &self.tokens[self.pos..];
        rest.iter().find(|t| !layout(&t.kind)).unwrap_or(&self.tokens[self.tokens.len() - 1])
    }

    /// Where a comment stands in place of the body after the line at `opener_column`, which says
    /// that the body is empty on purpose. The empty body takes this position, so that the comment
    /// stays with it.
    pub(super) fn comment_as_body(&self, opener_column: u32) -> Option<Span> {
        let next = self.next_written_token();
        (next.comment_column > opener_column)
            .then(|| Span::new(next.span.file_id, next.comment_end, next.comment_end))
    }

    /// The column of the line holding the token before the cursor.
    fn previous_line_column(&self) -> u32 {
        let mut i = self.pos - 1;
        while i > 0 && !self.tokens[i].newline_before {
            i -= 1;
        }
        self.tokens[i].column
    }

    /// A `then`, `else` or match arm with no body, on a line at `branch_column`, is an error when
    /// the line after it was meant to be the body: it is level with that line, or that line is
    /// itself out of place. A line that returns to an enclosing block, or a comment indented as
    /// the body would be, leaves the body empty.
    /// Returns the position of the empty body when a comment stands for it.
    pub(super) fn check_empty_branch(&mut self, branch_column: u32, is_arm: bool) -> Option<Span> {
        // The line that opens the body is the `if` for a `then`, which may end a continuation line.
        let mut keyword = self.pos - 1;
        while keyword > 0 && self.tokens[keyword].kind == TokenKind::Newline {
            keyword -= 1;
        }
        let opener_column = if self.tokens[keyword].kind == TokenKind::Then {
            branch_column
        } else {
            self.previous_line_column()
        };
        let comment = self.comment_as_body(opener_column);
        if comment.is_some() {
            return comment;
        }
        let next_is_a_statement = self.newline_before_current()
            && !matches!(
                self.peek_kind(),
                TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
                    | TokenKind::Comma
                    | TokenKind::Else
                    | TokenKind::Is
                    | TokenKind::Has
                    | TokenKind::Indent
                    | TokenKind::Dedent
                    | TokenKind::Newline
                    | TokenKind::Eof
            );
        if !next_is_a_statement {
            return None;
        }
        let column = self.current_column();
        let in_place = is_arm || self.block_columns.last() == Some(&branch_column);
        if column < branch_column && in_place && self.block_columns.contains(&column) {
            return None;
        }
        if column < branch_column {
            let mut opener = self.pos - 1;
            while opener > 0 && !self.tokens[opener].newline_before {
                opener -= 1;
            }
            self.layout_error(
                self.tokens[opener].span,
                "this line is indented further than the block under it",
                "line it up with the statement before it",
            );
        } else {
            self.layout_error(
                self.current_span(),
                "this line is not indented further than the line that opens its block",
                "indent it",
            );
        }
        None
    }

    /// An `else` indented further than the `if` it binds to, at `position`, is meant for that `if`
    /// unless there is an `if` nested between the two that the column could also point at.
    pub(super) fn check_else_column(&mut self, position: usize, if_column: u32) {
        let column = self.current_column();
        if !self.newline_before_current() || column <= if_column {
            return;
        }
        let ambiguous = self.closed_ifs.iter().any(|inner| {
            inner.position > position
                && inner.column > if_column
                && (!inner.has_else || inner.column <= column)
                && !self.inside_brackets_after(position, inner.position)
        });
        if ambiguous {
            self.layout_error(
                self.current_span(),
                "this `else` does not line up with the `if` it belongs to",
                "line `else` up with its `if`",
            );
        }
    }

    /// Whether the token at `to` is inside a bracket opened after `from`.
    fn inside_brackets_after(&self, from: usize, to: usize) -> bool {
        let depth = self.tokens[from..to].iter().fold(0i32, |depth, t| match t.kind {
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth + 1,
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => depth - 1,
            _ => depth,
        });
        depth > 0
    }

    /// Inside brackets, a `return` that ends its line returns nothing, so a line indented under it
    /// is not its value.
    pub(super) fn check_line_under_return(&mut self, return_column: u32) {
        if self.newline_before_current()
            && self.current_column() > return_column
            && !matches!(
                self.peek_kind(),
                TokenKind::RParen
                    | TokenKind::RBracket
                    | TokenKind::RBrace
                    | TokenKind::Comma
                    | TokenKind::Else
                    | TokenKind::Indent
                    | TokenKind::Dedent
                    | TokenKind::Newline
                    | TokenKind::Eof
            )
        {
            self.layout_error(
                self.current_span(),
                "`return` ends the line above, so this is not the value it returns",
                "put the value on the same line as `return`",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::parser::Parser;
    use lin_lex::Lexer;

    /// Line and message of each diagnostic.
    fn errors(source: &str) -> Vec<(usize, String)> {
        let mut parser = Parser::new(Lexer::new(source, 0).tokenize());
        parser.parse_module();
        parser
            .diagnostics
            .iter()
            .map(|d| {
                let line = source.chars().take(d.span.start as usize).filter(|&c| c == '\n').count() + 1;
                (line, d.message.clone())
            })
            .collect()
    }

    fn assert_one_error(source: &str, line: usize, message: &str) {
        let found = errors(source);
        assert!(
            found.len() == 1 && found[0].0 == line && found[0].1.contains(message),
            "expected `{message}` on line {line}, got {found:?} for:\n{source}"
        );
    }

    /// `body` as the body of a function outside brackets; its first line is line 2.
    fn top(body: &str) -> String {
        format!("val f = (x: Int32) =>\n{body}  return x\n")
    }

    /// `body` as the body of a lambda inside parentheses; its first line is line 2.
    fn inline(body: &str) -> String {
        format!("xs.for(x =>\n{body})\n")
    }

    const DEEPER: &str = "indented further than the one before it";
    const UNDER: &str = "indented further than the block under it";
    const NO_BLOCK: &str = "matches no block";
    const ELSE: &str = "`else` does not line up";
    const FLAT: &str = "not indented further than the line that opens its block";
    const RETURN: &str = "`return` ends the line above";

    #[test]
    fn if_indented_further_than_its_branch() {
        assert_one_error(&inline("  val y = x\n        if y > 5 then\n    n = 1\n"), 3, UNDER);
        assert_one_error(&top("  var n = 0\n      if x > 5 then\n    n = 1\n"), 3, DEEPER);
    }

    #[test]
    fn branch_level_with_the_line_that_opens_it() {
        assert_one_error(&top("  if x > 5 then\n  print(x)\n"), 3, FLAT);
        assert_one_error(&top("  if x > 5 then\n    print(x)\n  else\n  print(x)\n"), 5, FLAT);
        assert_one_error(&inline("  if x then\n  n = 1\n"), 3, FLAT);
        assert_one_error(&inline("  if x then\n    n = 1\n  else\n  n = 2\n"), 5, FLAT);
        assert_one_error(&inline("  match x\n    is 1 => n = 1\n    else =>\n    n = 2\n"), 5, FLAT);
    }

    #[test]
    fn outside_brackets_an_indent_or_a_dedent_to_no_block() {
        assert_one_error(&top("  var n = 0\n      n = 1\n"), 3, DEEPER);
        assert_one_error("print(1)\n    print(2)\n", 2, DEEPER);
        assert_one_error("val a = match x\n  is 1 => 1\n      is 2 => 2\n  else => 3\n", 3, DEEPER);
        assert_one_error(&top("  if x > 5 then\n      print(1)\n    print(2)\n"), 4, NO_BLOCK);
        assert_one_error("val f = () =>\n    print(1)\n  print(2)\n", 3, NO_BLOCK);
    }

    #[test]
    fn else_between_two_ifs() {
        let nested = "  if x then\n      if y then\n        n = 1\n    else\n      n = 2\n";
        assert_one_error(&inline(nested), 5, ELSE);
        assert_one_error(&top(nested), 5, ELSE);
        let complete = "  if x then\n    if y then\n      n = 1\n    else\n      n = 2\n      else\n    n = 3\n";
        assert_one_error(&inline(complete), 7, ELSE);
    }

    #[test]
    fn line_under_a_return_that_ends_its_line() {
        assert_one_error(&inline("  if x then\n    return\n      n\n"), 4, RETURN);
    }

    #[test]
    fn a_comment_indented_as_a_body_leaves_it_empty_on_purpose() {
        for source in [
            "if a then\n  // todo\nprint(1)\n",
            "if a then\n  print(1)\nelse\n  // todo\nprint(2)\n",
            "match x\n  is 1 =>\n    // todo\n  else => 2\nprint(1)\n",
            "match x\n  is 1 => 2\n  else =>\n    // todo\nprint(1)\n",
            "xs.for(x =>\n  if a then\n    // todo\n  print(1)\n)\n",
            "xs.for(x =>\n  if a then\n    print(1)\n  else\n    // todo\n  print(2)\n)\n",
            "xs.for(x =>\n  match x\n    is 1 => 2\n    else =>\n      // todo\n  print(1)\n)\n",
        ] {
            assert_eq!(errors(source), Vec::new(), "for:\n{source}");
        }
    }

    #[test]
    fn a_comment_level_with_the_opening_line_or_trailing_it_is_not_a_body() {
        assert_one_error(&top("  if x > 5 then\n  // note\n  print(x)\n"), 4, FLAT);
        assert_one_error(&top("  if x > 5 then // note\n  print(x)\n"), 3, FLAT);
        assert_one_error(&inline("  if x then\n// note\n  n = 1\n"), 4, FLAT);
        assert_one_error(&inline("  if x then\n    n = 1\n  else\n  // note\n  n = 2\n"), 6, FLAT);
        assert_one_error(&inline("  match x\n    is 1 => n = 1\n    else =>\n    // note\n    n = 2\n"), 6, FLAT);
    }

    #[test]
    fn layouts_read_as_they_are_laid_out_are_accepted() {
        for source in [
            "val a = if c then\n  1\nelse if d then\n  2\nelse\n  3\n",
            "val a = [if c then\n  1\nelse\n  2]\n",
            "val a = (if c then 1\n  else 2\n)\n",
            "val x =\n5\n",
            "val f = () =>\nprint(1)\nprint(2)\n",
            "val f = (a) =>\n  val y =\n  a\n  return y\n",
            "match x\n  is 1 => 1\n  else =>\n  2\n",
            "xs.for(x =>\nprint(x)\n)\n",
            "xs.for(x =>\n)\n",
            "xs.for(x =>\n  val y = x +\n      1\n  if y > 5 &&\n      y < 9 then\n    print(y)\n  else\n    print(y)\n  y\n    .foo()\n)\n",
            "xs.for(x =>\n  n = 1\n      n = 2\n  if x then\n    n = 1\n        n = 2\n)\n",
            "xs.for(x =>\n  if x then n = 1\n      n = 2\n)\n",
            "xs.for(x =>\n  if x then\n      n = 1\n    n = 2\n)\n",
            "xs.for(x =>\n  if x then\n    n = 1\n      else\n    n = 2\n)\n",
            "xs.for(x =>\n  if x then\n    n = 1\n      else if y then\n    n = 2\n)\n",
            "xs.for(x =>\n  if x then\n    if y then\n      // nothing\n  n = 2\n)\n",
            "xs.for(x =>\n  print(x)\n  if x then\n  )\n",
        ] {
            assert_eq!(errors(source), Vec::new(), "for:\n{source}");
        }
    }
}
