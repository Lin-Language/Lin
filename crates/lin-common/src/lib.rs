pub mod hash;
pub mod inline_lowered;
pub mod layout;
pub mod shape;
pub mod stdlib_effects;

/// Mangle a module key (the canonical import path, see `lin-compile`'s `module_key`) into the
/// symbol prefix of that module's exports. Stdlib keys (`std/...`) keep the historical readable
/// form (`std_iter`), which other passes match by name. A user key is sanitised AND suffixed with
/// a 64-bit FNV-1a hash of the exact key, because the sanitising alone is lossy (`./a_b/leaf`,
/// `./a/b_leaf` and `./a-b/leaf` would otherwise share one prefix and so one symbol namespace).
pub fn mangle_module_key(key: &str) -> String {
    let readable: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect();
    if key.starts_with("std/") {
        return readable;
    }
    let mut h: u64 = 0xcbf29ce484222325;
    for b in key.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{}_h{:016x}", readable, h)
}

pub mod tags;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Span {
    pub file_id: u32,
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(file_id: u32, start: u32, end: u32) -> Self {
        Self { file_id, start, end }
    }

    pub fn dummy() -> Self {
        Self { file_id: 0, start: 0, end: 0 }
    }

    /// A span covering from this span's start to `other`'s end, in `self`'s file. Used to
    /// recover the full source extent of a compound AST node (e.g. opening `(` .. closing `)`)
    /// from the two delimiter spans the parser already holds. If `other` lies in a different
    /// file (e.g. a dummy span), `self` is returned unchanged so the result stays well-formed.
    pub fn to(self, other: Span) -> Self {
        if other.file_id != self.file_id {
            return self;
        }
        Self { file_id: self.file_id, start: self.start.min(other.start), end: self.end.max(other.end) }
    }

    pub fn line_col(&self, source: &str) -> (usize, usize) {
        let offset = self.start as usize;
        let mut line = 1;
        let mut col = 1;
        for (i, ch) in source.char_indices() {
            if i >= offset {
                break;
            }
            if ch == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        (line, col)
    }
}

/// An explicit numeric type suffix on a literal (e.g. `42i8`, `3.14f32`, `5u64`).
/// Carried from the lexer through the surface AST so the type checker can pin the
/// literal's type, overriding context/default inference (spec §2.6). `None` ⇒ no suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumSuffix {
    I8, I16, I32, I64,
    U8, U16, U32, U64,
    F32, F64,
}

impl NumSuffix {
    /// The type an integer suffix names, with its smallest and largest values.
    pub fn int_range(self) -> Option<(&'static str, i128, i128)> {
        Some(match self {
            NumSuffix::I8 => ("Int8", i8::MIN.into(), i8::MAX.into()),
            NumSuffix::I16 => ("Int16", i16::MIN.into(), i16::MAX.into()),
            NumSuffix::I32 => ("Int32", i32::MIN.into(), i32::MAX.into()),
            NumSuffix::I64 => ("Int64", i64::MIN.into(), i64::MAX.into()),
            NumSuffix::U8 => ("UInt8", 0, u8::MAX.into()),
            NumSuffix::U16 => ("UInt16", 0, u16::MAX.into()),
            NumSuffix::U32 => ("UInt32", 0, u32::MAX.into()),
            NumSuffix::U64 => ("UInt64", 0, u64::MAX.into()),
            NumSuffix::F32 | NumSuffix::F64 => return None,
        })
    }

    /// Parse the suffix letters after the digits (e.g. "i64", "u8", "f32").
    /// Returns `None` for an unrecognised suffix.
    pub fn parse(s: &str) -> Option<NumSuffix> {
        match s {
            "i8" => Some(NumSuffix::I8),
            "i16" => Some(NumSuffix::I16),
            "i32" => Some(NumSuffix::I32),
            "i64" => Some(NumSuffix::I64),
            "u8" => Some(NumSuffix::U8),
            "u16" => Some(NumSuffix::U16),
            "u32" => Some(NumSuffix::U32),
            "u64" => Some(NumSuffix::U64),
            "f32" => Some(NumSuffix::F32),
            "f64" => Some(NumSuffix::F64),
            _ => None,
        }
    }

    /// True for `f32`/`f64`.
    pub fn is_float(self) -> bool {
        matches!(self, NumSuffix::F32 | NumSuffix::F64)
    }
}

#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub span: Span,
    pub message: String,
    pub severity: Severity,
    /// Secondary spans with contextual messages (e.g. "type defined here").
    pub notes: Vec<(Span, String)>,
    /// Optional suggestion text shown below the error.
    pub help: Option<String>,
    /// Absolute path of the source file this diagnostic belongs to. `None` means "the entry file
    /// passed on the command line". Set by the compile pipeline when an error originates in an
    /// imported module rather than the main source.
    pub file: Option<String>,
    /// Secondary spans in other files than the diagnostic's own.
    pub related: Vec<RelatedNote>,
}

#[derive(Debug, Clone)]
pub struct RelatedNote {
    /// The module path until the compile pipeline replaces it with the source file's path.
    pub file: String,
    pub source: String,
    pub span: Span,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

impl Diagnostic {
    pub fn error(span: Span, message: impl Into<String>) -> Self {
        Self { span, message: message.into(), severity: Severity::Error, notes: Vec::new(), help: None, file: None, related: Vec::new() }
    }

    pub fn warning(span: Span, message: impl Into<String>) -> Self {
        Self { span, message: message.into(), severity: Severity::Warning, notes: Vec::new(), help: None, file: None, related: Vec::new() }
    }

    pub fn with_note(mut self, span: Span, message: impl Into<String>) -> Self {
        self.notes.push((span, message.into()));
        self
    }

    pub fn with_help(mut self, message: impl Into<String>) -> Self {
        self.help = Some(message.into());
        self
    }

    pub fn with_file(mut self, path: impl Into<String>) -> Self {
        self.file = Some(path.into());
        self
    }

    /// Render this diagnostic to stderr using ariadne with source context.
    /// `file_name` is the display name shown in the report header.
    /// `source` is the full source text for span resolution.
    pub fn render(&self, file_name: &str, source: &str) {
        use ariadne::{Color, ColorGenerator, Label, Report, ReportKind};

        let kind = match self.severity {
            Severity::Error => ReportKind::Error,
            Severity::Warning => ReportKind::Warning,
        };

        let mut colors = ColorGenerator::new();
        let primary_color = match self.severity {
            Severity::Error => Color::Red,
            Severity::Warning => Color::Yellow,
        };

        let start = self.span.start as usize;
        let end = (self.span.end as usize).max(start + 1);

        // ariadne prints the report message in TWO places: the header (`Error: <msg>`) and the
        // primary label under the span. For a multi-line message — e.g. a type-mismatch with an
        // appended `↳` drill-down breakdown — repeating the whole block in both spots is noise.
        // Show only the first line (the summary) in the header; the label carries the full message
        // (summary + breakdown) once, under the offending span.
        let header_msg = self.message.split('\n').next().unwrap_or(&self.message);

        let mut report = Report::build(kind, (file_name.to_string(), start..end))
            .with_message(header_msg)
            .with_label(
                Label::new((file_name.to_string(), start..end))
                    .with_message(&self.message)
                    .with_color(primary_color),
            );

        for (note_span, note_msg) in &self.notes {
            let ns = note_span.start as usize;
            let ne = (note_span.end as usize).max(ns + 1);
            report = report.with_label(
                Label::new((file_name.to_string(), ns..ne))
                    .with_message(note_msg)
                    .with_color(colors.next()),
            );
        }

        if let Some(ref help) = self.help {
            report = report.with_help(help);
        }

        let mut sources = vec![(file_name.to_string(), source.to_string())];
        for note in &self.related {
            let ns = note.span.start as usize;
            let ne = (note.span.end as usize).max(ns + 1);
            report = report.with_label(
                Label::new((note.file.clone(), ns..ne))
                    .with_message(&note.message)
                    .with_color(colors.next()),
            );
            sources.push((note.file.clone(), note.source.clone()));
        }

        report
            .finish()
            .eprint(ariadne::sources(sources))
            .unwrap_or_else(|_| {
                // Fallback: plain text if ariadne can't render.
                let (line, col) = self.span.line_col(source);
                eprintln!("{}:{}:{}: {:?}: {}", file_name, line, col, self.severity, self.message);
            });
    }
}

// -------------------------------------------------------------------------
// Edit distance & suggestions
// -------------------------------------------------------------------------

/// Wagner-Fischer edit distance between two strings.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (m, n) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in 0..=m { dp[i][0] = i; }
    for j in 0..=n { dp[0][j] = j; }
    for i in 1..=m {
        for j in 1..=n {
            dp[i][j] = if a[i - 1] == b[j - 1] {
                dp[i - 1][j - 1]
            } else {
                1 + dp[i - 1][j].min(dp[i][j - 1]).min(dp[i - 1][j - 1])
            };
        }
    }
    dp[m][n]
}

/// Return the closest match from `candidates` to `name` if within `max_dist`, else `None`.
pub fn closest_match<'a>(name: &str, candidates: impl Iterator<Item = &'a str>, max_dist: usize) -> Option<&'a str> {
    candidates
        .map(|c| (c, edit_distance(name, c)))
        .filter(|(_, d)| *d <= max_dist)
        .min_by_key(|(_, d)| *d)
        .map(|(c, _)| c)
}

use std::collections::HashMap;

#[derive(Debug, Default)]
pub struct Interner {
    map: HashMap<String, u32>,
    strings: Vec<String>,
}

impl Interner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.map.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        self.strings.push(s.to_string());
        self.map.insert(s.to_string(), id);
        id
    }

    pub fn resolve(&self, id: u32) -> &str {
        &self.strings[id as usize]
    }
}
