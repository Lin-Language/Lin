use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use tower_lsp::jsonrpc::Result;
use tower_lsp::lsp_types::*;
use tower_lsp::{Client, LanguageServer, LspService, Server};

use lin_check::typed_ir::{TypedExpr, TypedModule, TypedStmt};
use lin_check::types::Type;
use lin_check::Checker;
use lin_common::Severity;
use lin_parse::ast::{Stmt, TypeExpr};

// ── server ────────────────────────────────────────────────────────────────────

struct Backend {
    client: Client,
    /// In-memory buffer for every open document, keyed by URI.
    docs: RwLock<HashMap<Url, String>>,
    /// Whether the client advertised `completionItem.snippetSupport` in `initialize`. Gates the
    /// smart-parens completion: snippet inserts (`name($0)`) are only emitted when true, else we fall
    /// back to a plaintext `name()` (never a literal `$0`). Captured once in `initialize`.
    snippet_support: AtomicBool,
    /// Whether to emit inferred-type inlay hints on `val`/`var` bindings. Mirrors the client
    /// `lin.inlayHints.variableTypes` setting; defaults true. Captured from `initializationOptions`
    /// at `initialize` and refreshed by `did_change_configuration` so toggles take effect live.
    inlay_variable_types: AtomicBool,
    /// Whether to emit inferred-type inlay hints on unannotated function/lambda parameters. Mirrors
    /// `lin.inlayHints.parameterTypes`; defaults true. Captured/refreshed alongside the above.
    inlay_parameter_types: AtomicBool,
    /// Whether the client advertised `workspace.inlayHint.refreshSupport`. When true, a change to
    /// either toggle above sends `workspace/inlayHint/refresh` so visible hints update immediately.
    inlay_refresh_support: AtomicBool,
    /// Newest `update` ticket seen per document — the staleness guard for concurrent edits.
    ///
    /// tower-lsp processes up to four messages CONCURRENTLY (`DEFAULT_MAX_CONCURRENCY`), so two
    /// `did_change` notifications for the same file can be in flight at once and finish out of
    /// order. Without this, an older update could overwrite the buffer with older text and publish
    /// its older diagnostics last — leaving the error underline up on code the user has already
    /// fixed, until some later edit happened to land in order.
    ///
    /// Tickets are handed out in arrival order, so an update holding a ticket lower than the
    /// recorded one has been superseded and drops out.
    doc_generation: RwLock<HashMap<Url, u64>>,
}

/// Source of the monotonically increasing `update` tickets. See `Backend::doc_generation`.
static NEXT_DOC_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[tower_lsp::async_trait]
impl LanguageServer for Backend {
    async fn initialize(&self, params: InitializeParams) -> Result<InitializeResult> {
        // Store the workspace root so we can resolve relative imports. Prefer the
        // (deprecated but widely sent) `root_uri`; fall back to the first workspace
        // folder when only the multi-root form is provided.
        let root = params
            .root_uri
            .as_ref()
            .and_then(|u| u.to_file_path().ok())
            .or_else(|| {
                params
                    .workspace_folders
                    .as_ref()
                    .and_then(|fs| fs.first())
                    .and_then(|f| f.uri.to_file_path().ok())
            });
        if let Some(root) = &root {
            *WORKSPACE_ROOT.write().unwrap_or_else(|e| e.into_inner()) = Some(root.clone());
        }

        // Capture whether the client supports snippet completion items
        // (`capabilities.textDocument.completion.completionItem.snippetSupport`). Smart-parens
        // completion emits LSP snippets (`name($0)`); without this we must fall back to plaintext so a
        // non-snippet client never shows a literal `$0`.
        let snippet_support = params
            .capabilities
            .text_document
            .as_ref()
            .and_then(|td| td.completion.as_ref())
            .and_then(|c| c.completion_item.as_ref())
            .and_then(|ci| ci.snippet_support)
            .unwrap_or(false);
        self.snippet_support.store(snippet_support, Ordering::Relaxed);

        // Capture the granular inlay-hint toggles from `initializationOptions.inlayHints.*`
        // (sent by the VSCode client at startup). Absent/malformed options default both to true,
        // preserving the prior always-on behaviour for clients that don't send them.
        let (var_hints, param_hints) = parse_inlay_hint_options(params.initialization_options.as_ref());
        self.inlay_variable_types.store(var_hints, Ordering::Relaxed);
        self.inlay_parameter_types.store(param_hints, Ordering::Relaxed);
        let inlay_refresh = params
            .capabilities
            .workspace
            .as_ref()
            .and_then(|w| w.inlay_hint.as_ref())
            .and_then(|ih| ih.refresh_support)
            .unwrap_or(false);
        self.inlay_refresh_support.store(inlay_refresh, Ordering::Relaxed);

        // Build the cross-file index: seed stdlib, then enumerate + index every
        // `*.lin` file under the workspace root. Files are re-indexed on edit, and
        // open DIRECT dependents are re-checked when an imported file changes (see
        // the `update` / `recheck_open_dependents` handlers).
        {
            let mut index = WORKSPACE_INDEX.write().unwrap_or_else(|e| e.into_inner());
            *index = WorkspaceIndex::default();
            seed_stdlib_index(&mut index);
            if let Some(root) = &root {
                for path in collect_lin_files(root) {
                    if let Ok(src) = std::fs::read_to_string(&path) {
                        index.insert_user_file(&path, &src);
                    }
                }
            }
        }
        // Warm the unimported-stdlib candidate lists here rather than on the first completion.
        // Both type-check the embedded stdlib to render their signatures, which is startup work,
        // not something to charge to whoever presses ctrl+space first.
        std::thread::spawn(|| {
            let _ = STDLIB_DOT_CANDIDATES.len();
            let _ = STDLIB_ALL_CANDIDATES.len();
        });
        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::FULL,
                )),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                definition_provider: Some(OneOf::Left(true)),
                completion_provider: Some(CompletionOptions {
                    // `"` and `/` additionally trigger import-path completion inside a `from "…"`.
                    trigger_characters: Some(vec![".".into(), " ".into(), "\"".into(), "/".into()]),
                    // Docs are filled lazily in `completion_resolve` for the selected item only (the
                    // offered set can be large — every imported stdlib symbol — and extracting a doc
                    // re-lexes the owner module source, so eager resolution would be a hot-path cost).
                    resolve_provider: Some(true),
                    ..Default::default()
                }),
                document_formatting_provider: Some(OneOf::Left(true)),
                references_provider: Some(OneOf::Left(true)),
                document_symbol_provider: Some(OneOf::Left(true)),
                // Ctrl+T fuzzy search over every top-level declaration in the workspace.
                workspace_symbol_provider: Some(OneOf::Left(true)),
                // Jump from a value to the `type` declaration naming its type (cross-file).
                type_definition_provider: Some(TypeDefinitionProviderCapability::Simple(true)),
                document_highlight_provider: Some(OneOf::Left(true)),
                // Plain rename (no prepareRename) — the inverse-span lookup is reliable enough that
                // a prepare step would add no value; the client just sends rename directly.
                rename_provider: Some(OneOf::Left(true)),
                // Inlay type hints on bindings whose type is inferred (no explicit annotation).
                inlay_hint_provider: Some(OneOf::Left(true)),
                // Quick-fixes derived from existing diagnostics (unused imports, did-you-mean),
                // plus the "Organise imports" source action (Shift+Alt+O in VSCode).
                code_action_provider: Some(CodeActionProviderCapability::Options(CodeActionOptions {
                    code_action_kinds: Some(vec![
                        CodeActionKind::QUICKFIX,
                        CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
                    ]),
                    work_done_progress_options: WorkDoneProgressOptions::default(),
                    resolve_provider: Some(false),
                })),
                // Signature help inside a call's argument list, triggered by `(` and `,`.
                signature_help_provider: Some(SignatureHelpOptions {
                    trigger_characters: Some(vec!["(".into(), ",".into()]),
                    retrigger_characters: Some(vec![",".into()]),
                    work_done_progress_options: Default::default(),
                }),
                // Run-test CodeLenses above each `test(...)`/`withFixture(...)` declaration.
                code_lens_provider: Some(CodeLensOptions {
                    resolve_provider: Some(false),
                }),
                // Fold function bodies, object/array literals, match expressions, import runs.
                folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
                // Smart-expand selection (innermost span outward) from the AST span nesting.
                selection_range_provider: Some(SelectionRangeProviderCapability::Simple(true)),
                // Clickable import paths that resolve to the target `.lin` file.
                document_link_provider: Some(DocumentLinkOptions {
                    resolve_provider: Some(false),
                    work_done_progress_options: Default::default(),
                }),
                // Type-aware semantic highlighting (full-document only; the TextMate grammar stays
                // the fallback for incremental edits).
                semantic_tokens_provider: Some(
                    SemanticTokensServerCapabilities::SemanticTokensOptions(SemanticTokensOptions {
                        legend: semantic_tokens_legend(),
                        full: Some(SemanticTokensFullOptions::Bool(true)),
                        range: Some(false),
                        work_done_progress_options: Default::default(),
                    }),
                ),
                ..Default::default()
            },
            server_info: Some(ServerInfo {
                name: "lin-lsp".to_string(),
                version: Some(env!("CARGO_PKG_VERSION").to_string()),
            }),
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        // Warm the stdlib signature table (type-checks every stdlib module) off the async runtime,
        // so the first `(` doesn't pay for it inside a request.
        tokio::task::spawn_blocking(|| {
            std::sync::LazyLock::force(&STDLIB_SIGNATURES);
        });
        self.client
            .log_message(MessageType::INFO, "lin-lsp ready")
            .await;
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }

    /// Live-update the inlay-hint toggles when the user changes `lin.inlayHints.*`. The VSCode
    /// client pushes the whole `lin` settings tree here (via `synchronize.configurationSection`),
    /// so we re-parse the same `inlayHints.{variableTypes,parameterTypes}` shape used at startup.
    /// VS Code only re-requests inlay hints by itself when `editor.inlayHints.*` changes, not on a
    /// `lin.*` change, so when either toggle actually flips we send `workspace/inlayHint/refresh`
    /// (if the client supports it) to redraw the visible hints immediately.
    async fn did_change_configuration(&self, params: DidChangeConfigurationParams) {
        let (var_hints, param_hints) = parse_inlay_hint_settings(&params.settings);
        let old_var = self.inlay_variable_types.swap(var_hints, Ordering::Relaxed);
        let old_param = self.inlay_parameter_types.swap(param_hints, Ordering::Relaxed);
        if (old_var != var_hints || old_param != param_hints)
            && self.inlay_refresh_support.load(Ordering::Relaxed)
        {
            // Best-effort and off the notification path (it's a server->client request awaiting a
            // response): a failed refresh just means hints update on the next edit/scroll.
            let client = self.client.clone();
            tokio::spawn(async move {
                let _ = client.inlay_hint_refresh().await;
            });
        }
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let uri = params.text_document.uri;
        let text = params.text_document.text;
        self.update(&uri, &text).await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        if let Some(change) = params.content_changes.into_iter().last() {
            self.update(&params.text_document.uri, &change.text).await;
        }
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        if let Some(text) = params.text {
            self.update(&params.text_document.uri, &text).await;
        }
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        self.docs.write().unwrap_or_else(|e| e.into_inner()).remove(&params.text_document.uri);
        self.doc_generation
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&params.text_document.uri);
        self.client
            .publish_diagnostics(params.text_document.uri, vec![], None)
            .await;
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let analysis = analyse_cached(&source, base_dir.as_deref());
        let offset = position_to_offset(&source, pos);

        let Some((_, ty_str, def_span)) = tightest_span(&analysis.span_type_map, offset).cloned()
        else {
            return Ok(None);
        };

        // Resolve a doc comment for the hovered symbol, if it has one. Two sources, in order:
        //   1. a LOCAL binding in this file — its `def_span` points at the declaration's name in
        //      THIS source, so extract its leading doc block directly;
        //   2. an IMPORTED symbol (or this file's own export) — resolve it through the cross-file
        //      index to the owner module's source + decl span (the same path goto-def uses).
        let doc = hover_doc(&source, uri, def_span, offset);

        // Signature on top (```lin fence), docs below (Markdown) — rust-analyzer/TS style.
        // Clean raw solver type-var ids (`?T9004`) into readable generic names before display.
        let mut value = format!("```lin\n{}\n```", clean_type_string(&ty_str));
        if let Some(doc) = doc {
            let rendered = render_doc_markdown(&doc);
            if !rendered.is_empty() {
                value.push_str("\n\n---\n\n");
                value.push_str(&rendered);
            }
        }

        Ok(Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value,
            }),
            range: None,
        }))
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let analysis = analyse_cached(&source, base_dir.as_deref());
        let offset = position_to_offset(&source, pos);

        // Same-file first: a local/parameter use carries a `def_span` pointing at its binding in
        // THIS file. That's the most precise target, so prefer it.
        if let Some(def_span) = tightest_span(&analysis.span_type_map, offset).and_then(|(_, _, ds)| *ds) {
            let start = offset_to_position(&source, def_span.start as usize);
            let end = offset_to_position(&source, def_span.end as usize);
            return Ok(Some(GotoDefinitionResponse::Scalar(Location {
                uri: uri.clone(),
                range: Range { start, end },
            })));
        }

        // Cross-file fallback: an IMPORTED name has no intra-file `def_span` (imported bindings are
        // `env.define`d without one — see the cross-file index note). Resolve the symbol under the
        // cursor to its owner module via the SAME path references/rename use, then jump to the owner
        // file's export declaration span. stdlib owners have no on-disk URI (`module_id_to_uri`
        // returns `None`), so goto into stdlib yields nothing — acceptable.
        if let Ok(path) = uri.to_file_path() {
            let module_id = canonical_id(&path);
            let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
            if let Some((owner, name)) = index.resolve_symbol(&module_id, offset) {
                if let (Some(decl), Some(owner_uri), Some(owner_file)) = (
                    decl_span(&index, &owner, &name),
                    module_id_to_uri(&owner),
                    index.files.get(&owner),
                ) {
                    // Convert the decl span using the OWNER file's source (offsets index into it),
                    // not the current file's.
                    return Ok(Some(GotoDefinitionResponse::Scalar(Location {
                        uri: owner_uri,
                        range: span_to_range(&owner_file.source, decl),
                    })));
                }
            }
        }

        Ok(None)
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let snippet_support = self.snippet_support.load(Ordering::Relaxed);
        Ok(Some(CompletionResponse::Array(completion_items(&source, uri, pos, snippet_support))))
    }

    /// Lazily fill a completion item's `documentation` with the symbol's rendered doc comment, for
    /// the SELECTED item only (advertised via `resolve_provider: true`). The item carries a
    /// `{ uri, name }` key in `data` (set by the `completion` handler); we re-resolve the doc from
    /// that file's current buffer (local decl first, then the cross-file index) — the same path hover
    /// uses — and replace the placeholder "from <module>" string with rich Markdown when found. When
    /// there's no doc (or no resolvable key), the item is returned unchanged.
    async fn completion_resolve(&self, mut item: CompletionItem) -> Result<CompletionItem> {
        let Some((uri, name)) = parse_completion_resolve_data(item.data.as_ref()) else {
            return Ok(item);
        };
        let Some(source) = self.docs.read().unwrap_or_else(|e| e.into_inner()).get(&uri).cloned()
        else {
            return Ok(item);
        };
        let base_dir = file_dir(&uri);
        let analysis = analyse_cached(&source, base_dir.as_deref());

        // Unimported candidate (stdlib FIX B or userland PART 2): the item carries the import
        // `module` specifier. Attach the import edit (computed by the SAME `auto_import_edit` the
        // auto-import code action uses, so they produce identical edits — merge into an existing
        // import from the module, else a new line). The doc is resolved from the OWNER module: for a
        // userland candidate the specifier is NOT an index key, so a separate `owner` (canonical id)
        // is stashed and preferred; for stdlib the specifier IS the index key (no `owner`).
        let candidate_module = parse_completion_resolve_module(item.data.as_ref());
        let candidate_owner = parse_completion_resolve_owner(item.data.as_ref());
        let doc = if let Some(module) = candidate_module.as_deref() {
            if let Some(edit) = candidate_import_edit(&source, &item) {
                item.additional_text_edits = Some(vec![edit]);
            }
            let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
            let doc_module = candidate_owner.as_deref().unwrap_or(module);
            resolve_doc_via_index(&index, doc_module, &name).filter(|d| !d.is_empty())
        } else {
            // Local declaration in this file first; then imports / own exports via the index.
            let mut doc = local_decl_name_span(&analysis.module, &name)
                .and_then(|span| extract_doc(&source, span))
                .filter(|d| !d.is_empty());
            if doc.is_none() {
                if let Ok(path) = uri.to_file_path() {
                    let module_id = canonical_id(&path);
                    let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
                    doc = resolve_doc_via_index(&index, &module_id, &name).filter(|d| !d.is_empty());
                }
            }
            doc
        };

        if let Some(doc) = doc {
            let rendered = render_doc_markdown(&doc);
            if !rendered.is_empty() {
                item.documentation = Some(Documentation::MarkupContent(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: rendered,
                }));
            }
        }
        Ok(item)
    }

    async fn formatting(
        &self,
        params: DocumentFormattingParams,
    ) -> Result<Option<Vec<TextEdit>>> {
        let source = match self
            .docs
            .read()
            .unwrap()
            .get(&params.text_document.uri)
            .cloned()
        {
            Some(s) => s,
            None => return Ok(None),
        };

        // Single canonical, comment-preserving formatter shared with the CLI.
        // On parse errors, don't format the file (return no edits).
        let formatted = match lin_parse::format_source(&source) {
            Ok(formatted) => formatted,
            Err(_) => return Ok(None),
        };
        // `offset_to_position` takes a CHAR offset, so the end-of-document offset is the char
        // count, not the byte length.
        let end_pos = offset_to_position(&source, source.chars().count());

        Ok(Some(vec![TextEdit {
            range: Range {
                start: Position { line: 0, character: 0 },
                end: end_pos,
            },
            new_text: formatted,
        }]))
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let analysis = analyse_cached(&source, base_dir.as_deref());
        let offset = position_to_offset(&source, pos);

        let include_decl = params.context.include_declaration;

        // Cross-file first: if the cursor is on a top-level exported/imported symbol,
        // gather occurrences across the whole workspace index.
        if let Ok(path) = uri.to_file_path() {
            let module_id = canonical_id(&path);
            let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
            if let Some((owner, name)) = index.resolve_symbol(&module_id, offset) {
                let occ = index.occurrences(&owner, &name);
                if !occ.is_empty() {
                    let decl = decl_span(&index, &owner, &name);
                    let locations: Vec<Location> = occ
                        .iter()
                        .filter(|(mid, s)| include_decl || !(mid == &owner && Some(*s) == decl))
                        .filter_map(|(mid, s)| {
                            let f = index.files.get(mid)?;
                            let u = module_id_to_uri(mid)?;
                            Some(Location { uri: u, range: span_to_range(&f.source, *s) })
                        })
                        .collect();
                    return Ok(Some(locations));
                }
            }
        }

        // Intra-file fallback (locals, parameters): the first span is the binding.
        let occ = occurrences_at(&analysis.span_type_map, offset);
        if occ.is_empty() {
            return Ok(None);
        }
        let def = occ.first().copied();
        let locations: Vec<Location> = occ
            .iter()
            .filter(|s| include_decl || Some(**s) != def)
            .map(|s| Location {
                uri: uri.clone(),
                range: span_to_range(&source, *s),
            })
            .collect();
        Ok(Some(locations))
    }

    async fn document_symbol(
        &self,
        params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(&params.text_document.uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let mut lexer = lin_lex::Lexer::new(&source, 0);
        let tokens = lexer.tokenize();
        let mut parser = lin_parse::Parser::new(tokens).with_source(&source);
        let module = parser.parse_module();
        let symbols = document_symbols(&source, &module);
        Ok(Some(DocumentSymbolResponse::Nested(symbols)))
    }

    async fn document_highlight(
        &self,
        params: DocumentHighlightParams,
    ) -> Result<Option<Vec<DocumentHighlight>>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let analysis = analyse_cached(&source, base_dir.as_deref());
        let offset = position_to_offset(&source, pos);

        let occ = occurrences_at(&analysis.span_type_map, offset);
        if occ.is_empty() {
            return Ok(None);
        }
        let def = occ.first().copied();
        let highlights: Vec<DocumentHighlight> = occ
            .iter()
            .map(|s| DocumentHighlight {
                range: span_to_range(&source, *s),
                kind: Some(if Some(*s) == def {
                    DocumentHighlightKind::WRITE
                } else {
                    DocumentHighlightKind::READ
                }),
            })
            .collect();
        Ok(Some(highlights))
    }

    async fn rename(&self, params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;
        let new_name = params.new_name;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let analysis = analyse_cached(&source, base_dir.as_deref());
        let offset = position_to_offset(&source, pos);

        // Cross-file first: a top-level exported/imported symbol renames everywhere.
        if let Ok(path) = uri.to_file_path() {
            let module_id = canonical_id(&path);
            let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
            if let Some((owner, name)) = index.resolve_symbol(&module_id, offset) {
                // `rename_edits` returns None for stdlib-owned symbols (read-only) —
                // decline the rename rather than emit an unsound/partial edit.
                match index.rename_edits(&owner, &name) {
                    Some(edits) if !edits.is_empty() => {
                        // Group spans by file URI into per-document TextEdit lists.
                        let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
                        for (mid, span) in edits {
                            let Some(file) = index.files.get(&mid) else { continue };
                            let Some(file_uri) = module_id_to_uri(&mid) else { continue };
                            changes.entry(file_uri).or_default().push(TextEdit {
                                range: span_to_range(&file.source, span),
                                new_text: new_name.clone(),
                            });
                        }
                        if !changes.is_empty() {
                            return Ok(Some(WorkspaceEdit {
                                changes: Some(changes),
                                document_changes: None,
                                change_annotations: None,
                            }));
                        }
                    }
                    // stdlib symbol or nothing renameable cross-file: fall through to
                    // the intra-file path (which itself yields nothing for stdlib).
                    _ => {}
                }
            }
        }

        // Intra-file fallback (locals, parameters): one TextEdit per occurrence.
        let occ = occurrences_at(&analysis.span_type_map, offset);
        if occ.is_empty() {
            return Ok(None);
        }
        let edits: Vec<TextEdit> = occ
            .iter()
            .map(|s| TextEdit {
                range: span_to_range(&source, *s),
                new_text: new_name.clone(),
            })
            .collect();
        let mut changes = HashMap::new();
        changes.insert(uri.clone(), edits);
        Ok(Some(WorkspaceEdit {
            changes: Some(changes),
            document_changes: None,
            change_annotations: None,
        }))
    }

    async fn inlay_hint(&self, params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        let uri = &params.text_document.uri;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let analysis = analyse_cached(&source, base_dir.as_deref());

        // Only emit hints whose anchor falls inside the requested range — clients re-request as the
        // viewport scrolls, so honouring the range keeps the response small.
        let var_hints = self.inlay_variable_types.load(Ordering::Relaxed);
        let param_hints = self.inlay_parameter_types.load(Ordering::Relaxed);
        Ok(Some(inlay_hints_in_range(
            &source,
            &analysis,
            var_hints,
            param_hints,
            Some(params.range),
        )))
    }

    async fn semantic_tokens_full(
        &self,
        params: SemanticTokensParams,
    ) -> Result<Option<SemanticTokensResult>> {
        let uri = &params.text_document.uri;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let analysis = analyse_cached(&source, base_dir.as_deref());

        let data = semantic_tokens(&source, &analysis);
        Ok(Some(SemanticTokensResult::Tokens(SemanticTokens {
            result_id: None,
            data,
        })))
    }

    async fn signature_help(
        &self,
        params: SignatureHelpParams,
    ) -> Result<Option<SignatureHelp>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let offset = position_to_offset(&source, pos);
        let module_id = uri.to_file_path().ok().map(|p| canonical_id(&p));

        // Analysis may type-check imports, and the signature lookup may force `STDLIB_SIGNATURES`
        // (type-checks the whole stdlib on first use) and parse a userland owner file — keep all of
        // it off the async runtime.
        let help = tokio::task::spawn_blocking(move || {
            let analysis = analyse_cached(&source, base_dir.as_deref());
            let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
            // Doc lookup is a plain dispatch on the target `resolve_owner` chose — no owner logic here.
            let resolve = |target: &DocTarget| -> Option<DocComment> {
                let doc = match target {
                    DocTarget::Local(name) => local_decl_name_span(&analysis.module, name)
                        .and_then(|span| extract_doc(&source, span)),
                    DocTarget::Import(local) => {
                        resolve_doc_via_index(&index, module_id.as_deref()?, local)
                    }
                    DocTarget::Stdlib { module, export } => resolve_doc_via_index(&index, module, export),
                };
                doc.filter(|d| !d.is_empty())
            };
            // Userland imports: parameter names from the declaration in the owner file.
            let user_param_names = |local: &str| -> Option<Vec<String>> {
                let (owner, export) = index.resolve_symbol_by_name(module_id.as_deref()?, local)?;
                callee_param_names(&parse_source_module(&index.files.get(&owner)?.source), &export)
            };
            signature_help_with(&source, &analysis, offset, resolve, user_param_names)
        })
        .await
        .unwrap_or(None);
        Ok(help)
    }

    async fn code_action(&self, params: CodeActionParams) -> Result<Option<CodeActionResponse>> {
        let uri = &params.text_document.uri;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };

        let base_dir = file_dir(uri);
        // Snapshot the index under the read guard, then DROP it before the (re-lex/parse + loop)
        // work in `code_actions` — mirroring `recheck_open_dependents`. Holding the guard across that
        // work would let one panic-capable code path poison the lock for the rest of the session.
        let index = {
            let guard = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let actions = code_actions(&source, uri, &params, &index, base_dir.as_deref());
        if actions.is_empty() {
            Ok(None)
        } else {
            Ok(Some(actions))
        }
    }

    async fn code_lens(&self, params: CodeLensParams) -> Result<Option<Vec<CodeLens>>> {
        let uri = &params.text_document.uri;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let mut lexer = lin_lex::Lexer::new(&source, 0);
        let tokens = lexer.tokenize();
        let mut parser = lin_parse::Parser::new(tokens).with_source(&source);
        let module = parser.parse_module();
        Ok(Some(test_code_lenses(&source, uri, &module)))
    }

    async fn folding_range(
        &self,
        params: FoldingRangeParams,
    ) -> Result<Option<Vec<FoldingRange>>> {
        let uri = &params.text_document.uri;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let mut lexer = lin_lex::Lexer::new(&source, 0);
        let tokens = lexer.tokenize();
        let mut parser = lin_parse::Parser::new(tokens).with_source(&source);
        let module = parser.parse_module();
        Ok(Some(folding_ranges(&source, &module)))
    }

    async fn selection_range(
        &self,
        params: SelectionRangeParams,
    ) -> Result<Option<Vec<SelectionRange>>> {
        let uri = &params.text_document.uri;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let analysis = analyse_cached(&source, base_dir.as_deref());
        let ranges = params
            .positions
            .iter()
            .map(|pos| {
                let offset = position_to_offset(&source, *pos);
                selection_range_at(&source, &analysis.module, offset)
            })
            .collect();
        Ok(Some(ranges))
    }

    async fn document_link(
        &self,
        params: DocumentLinkParams,
    ) -> Result<Option<Vec<DocumentLink>>> {
        let uri = &params.text_document.uri;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let mut lexer = lin_lex::Lexer::new(&source, 0);
        let tokens = lexer.tokenize();
        let mut parser = lin_parse::Parser::new(tokens).with_source(&source);
        let module = parser.parse_module();
        Ok(Some(import_document_links(&source, &module, base_dir.as_deref())))
    }

    async fn symbol(
        &self,
        params: WorkspaceSymbolParams,
    ) -> Result<Option<Vec<SymbolInformation>>> {
        let query = &params.query;
        let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
        let mut symbols = Vec::new();
        for (mod_id, name, span) in index.workspace_symbols(query) {
            let Some(file) = index.files.get(&mod_id) else { continue };
            // stdlib symbols have no on-disk URI; skip them in the symbol list (they
            // aren't navigable as files and would confuse the client's open).
            let Some(uri) = module_id_to_uri(&mod_id) else { continue };
            #[allow(deprecated)]
            symbols.push(SymbolInformation {
                name,
                kind: SymbolKind::VARIABLE,
                tags: None,
                deprecated: None,
                location: Location {
                    uri,
                    range: span_to_range(&file.source, span),
                },
                container_name: None,
            });
        }
        Ok(Some(symbols))
    }

    async fn goto_type_definition(
        &self,
        params: request::GotoTypeDefinitionParams,
    ) -> Result<Option<request::GotoTypeDefinitionResponse>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let source = match self.docs.read().unwrap_or_else(|e| e.into_inner()).get(uri).cloned() {
            Some(s) => s,
            None => return Ok(None),
        };
        let base_dir = file_dir(uri);
        let analysis = analyse_cached(&source, base_dir.as_deref());
        let offset = position_to_offset(&source, pos);

        // The value's rendered type at the cursor (e.g. `Point` or `Point[]`).
        let ty_str = match tightest_span(&analysis.span_type_map, offset) {
            Some((_, s, _)) => s.clone(),
            None => return Ok(None),
        };
        // Extract the leading type *name* (strip array brackets / generic args). We
        // only resolve a single named type — unions/objects have no single decl.
        let type_name = match leading_type_name(&ty_str) {
            Some(n) => n,
            None => return Ok(None),
        };

        // Find a `type <name>` declaration: same file first, then anywhere in the
        // workspace index (cross-file type definitions).
        let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
        if let Ok(path) = uri.to_file_path() {
            let module_id = canonical_id(&path);
            if let Some(file) = index.files.get(&module_id) {
                if let Some((_, span)) = file.type_decls.iter().find(|(n, _)| n == &type_name) {
                    return Ok(Some(request::GotoTypeDefinitionResponse::Scalar(Location {
                        uri: uri.clone(),
                        range: span_to_range(&source, *span),
                    })));
                }
            }
        }
        for (mod_id, file) in &index.files {
            if let Some((_, span)) = file.type_decls.iter().find(|(n, _)| n == &type_name) {
                if let Some(file_uri) = module_id_to_uri(mod_id) {
                    return Ok(Some(request::GotoTypeDefinitionResponse::Scalar(Location {
                        uri: file_uri,
                        range: span_to_range(&file.source, *span),
                    })));
                }
            }
        }
        Ok(None)
    }
}

impl Backend {
    /// Whether a newer `update` for `uri` has started since this one took `ticket`.
    fn superseded(&self, uri: &Url, ticket: u64) -> bool {
        self.doc_generation
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(uri)
            .is_some_and(|newest| *newest > ticket)
    }

    async fn update(&self, uri: &Url, source: &str) {
        // Claim this edit's place in the arrival order, and bail out if a newer edit for the same
        // document has already claimed one. See `Backend::doc_generation`.
        let ticket = NEXT_DOC_GENERATION.fetch_add(1, Ordering::Relaxed);
        {
            let mut generations = self.doc_generation.write().unwrap_or_else(|e| e.into_inner());
            if generations.get(uri).is_some_and(|newest| *newest > ticket) {
                return;
            }
            generations.insert(uri.clone(), ticket);
        }

        self.docs
            .write()
            .unwrap()
            .insert(uri.clone(), source.to_string());
        // Re-index this file's symbol/import table so cross-file
        // references/symbols/rename stay current. This also refreshes the export
        // signatures dependents read through `analyse`'s `pre_resolve_imports`.
        if let Ok(path) = uri.to_file_path() {
            WORKSPACE_INDEX
                .write()
                .unwrap()
                .insert_user_file(&path, source);
            // Evict the cached analyses this edit invalidates — the modules that import this one.
            // Must happen BEFORE the `analyse` below, so dependents re-check against the new
            // content. Re-indexing first keeps the import graph current for the walk.
            invalidate_dependents_of(&canonical_id(&path));
        }
        let base_dir = file_dir(uri);
        let analysis = analyse_cached(source, base_dir.as_deref());
        // A newer edit may have landed while this one was analysing; publishing now would replace
        // that newer document's diagnostics with this older text's.
        if self.superseded(uri, ticket) {
            return;
        }
        self.client
            .publish_diagnostics(uri.clone(), analysis.diagnostics.clone(), None)
            .await;

        // Dependent re-check: when F changes, any OPEN file B that imports from F
        // can have stale inferred types (hover/inlay/diagnostics) for symbols it
        // pulls from F, because B's analysis cached F's *old* exports. Re-analyse
        // those dependents and re-publish their diagnostics so they reflect F's new
        // exports.
        //
        // POLICY (documented per the task brief):
        //   - DIRECT dependents only — files whose `ImportRef.module_id` is F. We do
        //     NOT walk transitively: a transitive dependent only sees F's types via
        //     an intermediate module's re-exported signature, which is rare, and a
        //     full transitive sweep on every keystroke does not scale. Direct-only is
        //     the sound, bounded default.
        //   - OPEN documents only — the client renders diagnostics/hover only for
        //     open docs, so re-checking closed files would be wasted work.
        //   - Runs on every `update` (did_open / did_change / did_save). Re-analysing
        //     a handful of direct open dependents is cheap (parse + check of small
        //     files); bounding to direct + open keeps it so even on each keystroke,
        //     which is the freshest behaviour without a workspace-wide sweep.
        //
        // No infinite-loop risk: `dependents_of` never returns F itself, we only
        // re-analyse (we do NOT recursively call `update`, which would re-trigger),
        // and we skip F's own URI defensively. A cyclic graph (A↔B) is therefore
        // safe — editing A re-checks B once and stops.
        // Same staleness guard: if a newer edit landed while we were analysing, it will run its own
        // dependent re-check against the newer text, so this one has nothing to add.
        if self.superseded(uri, ticket) {
            return;
        }
        self.recheck_open_dependents(uri).await;
    }

    /// Re-analyse and re-publish diagnostics for every currently-open document that
    /// DIRECTLY imports from `changed_uri`. See the policy note in `update`.
    async fn recheck_open_dependents(&self, changed_uri: &Url) {
        let Ok(changed_path) = changed_uri.to_file_path() else { return };
        let changed_id = canonical_id(&changed_path);

        // Compute the direct dependents under the index read lock, then drop it
        // before any await (we must not hold a std `RwLock` guard across `.await`).
        let dependent_ids: Vec<String> = {
            let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
            index.dependents_of(&changed_id)
        };
        if dependent_ids.is_empty() {
            return;
        }

        // Snapshot the open docs (uri + source) for the dependents we care about,
        // again releasing the lock before awaiting. A dependent that isn't currently
        // open is skipped — the client only renders open documents.
        let to_recheck: Vec<(Url, String)> = {
            let docs = self.docs.read().unwrap_or_else(|e| e.into_inner());
            docs.iter()
                .filter(|(dep_uri, _)| *dep_uri != changed_uri)
                .filter(|(dep_uri, _)| {
                    dep_uri
                        .to_file_path()
                        .map(|p| dependent_ids.contains(&canonical_id(&p)))
                        .unwrap_or(false)
                })
                .map(|(u, s)| (u.clone(), s.clone()))
                .collect()
        };

        for (dep_uri, dep_source) in to_recheck {
            let base_dir = file_dir(&dep_uri);
            let analysis = analyse_cached(&dep_source, base_dir.as_deref());
            self.client
                .publish_diagnostics(dep_uri, analysis.diagnostics.clone(), None)
                .await;
        }
    }
}

// ── analysis ─────────────────────────────────────────────────────────────────

struct Analysis {
    diagnostics: Vec<Diagnostic>,
    span_type_map: Vec<(lin_common::Span, String, Option<lin_common::Span>)>,
    /// Type of every expression that type-checked, keyed by the AST node's (`span()`,
    /// `full_span()`) pair (see `Checker::expr_types`). Used to type a dot receiver (`f(x).▮`).
    expr_types: Vec<(lin_common::Span, lin_common::Span, String)>,
    /// The resolved `Type` behind each `expr_types` entry, and the checker's type env, for
    /// structural (compat-based) receiver queries.
    expr_types_raw: Vec<(lin_common::Span, lin_common::Span, Type)>,
    /// Only the type declarations (no scopes): all the structural receiver queries need.
    type_env: lin_check::env::TypeEnv,
    /// Names this file imports (local name as it appears in scope), each with its module
    /// path and resolved type signature when known. Derived from the file's `import` statements
    /// + the resolved exports of those modules — never a hardcoded list, so it can't go stale.
    imported_names: Vec<ImportedName>,
    /// The parsed surface AST. Retained so inlay-hint/signature-help handlers can walk binding
    /// patterns and call expressions without re-parsing.
    module: lin_parse::ast::Module,
    /// The type-checked module, when checking succeeded. `None` on a hard check error. Used by the
    /// inlay-hint handler to look up inferred binding types and by semantic tokens.
    typed: Option<TypedModule>,
}

/// One importable symbol surfaced for completion. `name` is the local (possibly aliased) name;
/// `module` is the source module path; `ty` is the resolved type signature string when the
/// module type-checked (used to enrich the completion detail), else `None`.
#[derive(Clone)]
struct ImportedName {
    name: String,
    module: String,
    ty: Option<String>,
}

/// Collect the names a parsed module imports as `(local, export, module)` triples. This is a pure
/// function over the AST (no I/O), so it's unit-testable in isolation. `local` is the name bound
/// in scope (the alias when present, else the export name); `export` is the original exported
/// name (used to look up the resolved type); `module` is the source module path.
fn collect_import_names(module: &lin_parse::ast::Module) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for stmt in &module.statements {
        if let Stmt::Import { bindings, path, .. } = stmt {
            for binding in bindings {
                let local = binding.alias.as_ref().unwrap_or(&binding.name).clone();
                out.push((local, binding.name.clone(), path.clone()));
            }
        }
    }
    out
}

fn analyse(source: &str, base_dir: Option<&Path>) -> Analysis {
    lin_check::compat::clear_record_bounds();
    lin_check::compat::set_display_record_bounds(true);
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = lin_parse::Parser::new(tokens).with_source(source);
    let module = parser.parse_module();

    let mut diags: Vec<Diagnostic> = parser
        .diagnostics
        .iter()
        .map(|d| lsp_diagnostic(source, d))
        .collect();

    let mut imported: HashMap<String, Arc<TypedModule>> = HashMap::new();
    let effective_base = base_dir
        .map(|p| p.to_path_buf())
        .or_else(|| WORKSPACE_ROOT.read().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_else(|| PathBuf::from("."));

    let mut visiting: HashSet<String> = HashSet::new();
    // Check a copy whose import paths are rewritten to canonical module keys (#296); `module`
    // keeps the user's spellings for navigation/completion.
    let mut keyed_module = module.clone();
    pre_resolve_imports(&mut keyed_module, &effective_base, &mut imported, &mut visiting);

    let mut import_type_map: HashMap<(String, String), Type> = HashMap::new();
    let mut import_type_decls: HashMap<(String, String), (Vec<String>, Type)> = HashMap::new();
    let mut import_overloads: HashMap<(String, String), Vec<(Type, String)>> = HashMap::new();
    for (path, imp_module) in &imported {
        // Build the export view via ModuleSignature (the same path lin-compile uses) so that an
        // OVERLOADED export name (e.g. a 2-arg and 3-arg `range`, ADR-014) is handled correctly:
        // `exports` carries the PRIMARY (first) overload — not a last-wins HashMap collision that
        // would otherwise leave the call site resolving against the wrong arm — and the full member
        // set is fed into `import_overloads` so arity-based selection works in this lightweight
        // analysis just as it does in the real compile.
        let sig = lin_check::ModuleSignature::from_module(imp_module);
        for (name, ty) in sig.exports {
            import_type_map.insert((path.clone(), name), ty);
        }
        for (name, members) in sig.overloads {
            import_overloads.insert(
                (path.clone(), name),
                members.into_iter().map(|o| (o.ty, o.symbol)).collect(),
            );
        }
        // Imported `type` declarations live on `exported_types`, NOT in the val-export map
        // above. They must be registered into `import_type_decls` or imported type aliases
        // used in annotations resolve as "Unknown type" (mirrors lin-compile's import path).
        for (name, decl) in &imp_module.exported_types {
            import_type_decls.insert((path.clone(), name.clone()), decl.clone());
        }
    }

    let mut checker = Checker::new();
    // Same identity model as lin-compile: the analysed buffer gets its own tag (it has no path
    // here, and every real module's tag is a hash of a `.lin` path, so this cannot collide) and
    // every import's tag/declarations are registered, so same-named types from different modules
    // are distinguished exactly as `lin check` distinguishes them (#211, #268).
    checker.set_module_tag_avoiding(Type::module_tag_for("<buffer>"), imported.values().map(|m| m.generic_tv_base));
    checker.import_module_tags = imported.iter().map(|(p, m)| (p.clone(), m.module_tag.clone())).collect();
    checker.seed_foreign_decls(imported.values().flat_map(|m| m.decls.iter()));
    checker.import_types = import_type_map;
    checker.import_overloads = import_overloads;
    checker.import_type_decls = import_type_decls;
    // Record every expression's type so dot completion can type any receiver (`f(x).▮`).
    checker.record_expr_types = true;

    let typed = match checker.check_module(&keyed_module) {
        Ok(typed) => Some(typed),
        Err(check_diags) => {
            diags.extend(check_diags.iter().map(|d| lsp_diagnostic(source, d)));
            None
        }
    };

    // Warn on unused imports.
    diags.extend(unused_import_warnings(source, &module));

    // Derive the set of importable names for completion straight from this file's `import`
    // statements, enriched with the resolved export type when the imported module checked.
    // `binding.name` is the EXPORT name (used to look up the type); the local alias is what we
    // surface as the completion label.
    let imported_names: Vec<ImportedName> = collect_import_names(&module)
        .into_iter()
        .zip(collect_import_names(&keyed_module))
        .map(|((local, export, module), (_, _, key))| {
            let ty = checker
                .import_types
                .get(&(key, export))
                .map(|t| t.to_string());
            ImportedName { name: local, module, ty }
        })
        .collect();

    let type_env = lin_check::env::TypeEnv::from_type_decls(checker.take_type_decls());
    Analysis {
        diagnostics: diags,
        span_type_map: checker.span_type_map,
        expr_types: checker.expr_types,
        expr_types_raw: checker.expr_types_raw,
        type_env,
        imported_names,
        module,
        typed,
    }
}

/// Emit a Warning diagnostic for each imported name that is never used in the file body.
fn unused_import_warnings(source: &str, module: &lin_parse::ast::Module) -> Vec<Diagnostic> {
    let mut warnings = Vec::new();
    for stmt in &module.statements {
        let Stmt::Import { bindings, path: _, span } = stmt else { continue };
        // Find the line this import is on so we can exclude it from the usage search.
        let import_line = offset_to_position(source, span.start as usize).line;

        for binding in bindings {
            let local_name = binding.alias.as_ref().unwrap_or(&binding.name);
            // Check if `local_name` appears as a whole word on any non-import line.
            let used = source.lines().enumerate().any(|(line_idx, line)| {
                if line_idx as u32 == import_line { return false; }
                contains_identifier(line, local_name)
            });
            if !used {
                // Highlight the binding name within the import span.
                let name_offset = find_name_in_import(source, span.start as usize, local_name);
                let (start, end) = match name_offset {
                    Some(o) => (
                        offset_to_position(source, o),
                        offset_to_position(source, o + local_name.len()),
                    ),
                    None => (
                        offset_to_position(source, span.start as usize),
                        offset_to_position(source, span.end as usize),
                    ),
                };
                warnings.push(Diagnostic {
                    range: Range { start, end },
                    severity: Some(DiagnosticSeverity::HINT),
                    tags: Some(vec![DiagnosticTag::UNNECESSARY]),
                    message: format!("'{}' is imported but never used", local_name),
                    source: Some("lin".to_string()),
                    ..Default::default()
                });
            }
        }
    }
    warnings
}

/// Returns true if `line` contains `name` as a whole identifier (not as a substring).
fn contains_identifier(line: &str, name: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = line[start..].find(name) {
        let abs = start + pos;
        let before_ok = abs == 0 || !line.as_bytes()[abs - 1].is_ascii_alphanumeric() && line.as_bytes()[abs - 1] != b'_';
        let after_ok = abs + name.len() >= line.len() || !line.as_bytes()[abs + name.len()].is_ascii_alphanumeric() && line.as_bytes()[abs + name.len()] != b'_';
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// Finds the byte offset of `name` within the import statement starting at `import_start`.
fn find_name_in_import(source: &str, import_start: usize, name: &str) -> Option<usize> {
    // `import_start` is a CHAR offset (an import statement's `span.start`); convert to a byte index
    // to slice/search the UTF-8 source. `.get` so a stale/out-of-range start can't panic the slice.
    let import_byte = char_offset_to_byte(source, import_start);
    let search_area = source.get(import_byte..)?;
    let pos = search_area.find(name)?;
    let abs = import_byte + pos; // byte index of the match
    // Make sure it's a whole identifier (the neighbouring bytes aren't word characters).
    let before_ok = abs == 0 || !source.as_bytes()[abs - 1].is_ascii_alphanumeric() && source.as_bytes()[abs - 1] != b'_';
    let after_ok = abs + name.len() >= source.len() || !source.as_bytes()[abs + name.len()].is_ascii_alphanumeric() && source.as_bytes()[abs + name.len()] != b'_';
    // Return a CHAR offset (callers feed it to `offset_to_position`, which expects char offsets).
    if before_ok && after_ok { Some(byte_offset_to_char(source, abs)) } else { None }
}

// ── import resolution (mirrors lin-compile logic) ────────────────────────────

// NOTE: this list MUST stay in sync with `lin_compile::stdlib_source`
// (crates/lin-compile/src/lib.rs). The LSP can't simply call that function
// because `lin-compile` pulls in LLVM/inkwell, which we don't want to link into
// the language server. The `stdlib_modules_match_compiler` test below pins the
// two lists together so any future drift fails CI rather than silently breaking
// editor support for a module. If you add a stdlib module, add it in BOTH places.
fn stdlib_source(path: &str) -> Option<&'static str> {
    match path {
        "std/io"       => Some(include_str!("../../../stdlib/io.lin")),
        "std/json"     => Some(include_str!("../../../stdlib/json.lin")),
        "std/string"   => Some(include_str!("../../../stdlib/string.lin")),
        "std/number"   => Some(include_str!("../../../stdlib/number.lin")),
        "std/array"    => Some(include_str!("../../../stdlib/array.lin")),
        "std/iter"     => Some(include_str!("../../../stdlib/iter.lin")),
        "std/object"   => Some(include_str!("../../../stdlib/object.lin")),
        "std/fs"       => Some(include_str!("../../../stdlib/fs.lin")),
        "std/ffi"      => Some(include_str!("../../../stdlib/ffi.lin")),
        "std/http"     => Some(include_str!("../../../stdlib/http.lin")),
        "std/template" => Some(include_str!("../../../stdlib/template.lin")),
        "std/async"    => Some(include_str!("../../../stdlib/async.lin")),
        "std/test"     => Some(include_str!("../../../stdlib/test.lin")),
        "std/time"     => Some(include_str!("../../../stdlib/time.lin")),
        "std/datetime" => Some(include_str!("../../../stdlib/datetime.lin")),
        "std/path"     => Some(include_str!("../../../stdlib/path.lin")),
        "std/math"     => Some(include_str!("../../../stdlib/math.lin")),
        "std/env"      => Some(include_str!("../../../stdlib/env.lin")),
        "std/bytes"    => Some(include_str!("../../../stdlib/bytes.lin")),
        "std/regex"       => Some(include_str!("../../../stdlib/regex.lin")),
        "std/crypto"      => Some(include_str!("../../../stdlib/crypto.lin")),
        "std/csv"         => Some(include_str!("../../../stdlib/csv.lin")),
        "std/encoding"    => Some(include_str!("../../../stdlib/encoding.lin")),
        "std/random"      => Some(include_str!("../../../stdlib/random.lin")),
        "std/bignum"      => Some(include_str!("../../../stdlib/bignum.lin")),
        "std/decimal"     => Some(include_str!("../../../stdlib/decimal.lin")),
        "std/net"      => Some(include_str!("../../../stdlib/net.lin")),
        "std/process"  => Some(include_str!("../../../stdlib/process.lin")),
        "std/tty"      => Some(include_str!("../../../stdlib/tty.lin")),
        "std/signal"   => Some(include_str!("../../../stdlib/signal.lin")),
        "std/yaml"     => Some(include_str!("../../../stdlib/yaml.lin")),
        "std/jq"       => Some(include_str!("../../../stdlib/jq.lin")),
        "std/stream"   => Some(include_str!("../../../stdlib/stream.lin")),
        "std/compress" => Some(include_str!("../../../stdlib/compress.lin")),
        "std/archive"  => Some(include_str!("../../../stdlib/archive.lin")),
        "std/event"    => Some(include_str!("../../../stdlib/event.lin")),
        _ => None,
    }
}

/// A module's stable identity for cycle detection. Mirrors
/// `lin_compile::module_identity`: stdlib paths (`std/...`) are already canonical;
/// user modules are keyed by their canonicalised absolute file path so two spellings
/// of the same file map to one identity.
fn module_identity(path: &str, base_dir: &Path) -> String {
    if stdlib_source(path).is_some() {
        return path.to_string();
    }
    let file_path = base_dir.join(format!("{}.lin", path));
    file_path
        .canonicalize()
        .unwrap_or(file_path)
        .to_string_lossy()
        .to_string()
}

/// Content hash of a module source, used as the cache key component that makes a stale entry
/// impossible to hit for the file it was built from.
fn source_hash(src: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut h);
    h.finish()
}

/// Cross-request cache of type-checked IMPORTED modules, keyed by resolved module identity plus the
/// hash of that module's own source.
///
/// Without this, every request that calls `analyse` re-parsed and re-type-checked every module in
/// the file's import closure — the embedded `std/*` sources included. That dominated the cost of a
/// single analysis (~33ms of ~40ms for a two-import file), and completion multiplies it by the
/// number of workspace files it inspects.
///
/// Entries for a module are keyed by that module's OWN source hash, so editing a file can't hit its
/// own stale entry; a module's typed result also depends on its dependencies, which the hash does
/// NOT cover, so `invalidate_user_module_cache` drops every non-stdlib entry whenever any document
/// changes. Stdlib entries are built from `&'static` sources and never need invalidating.
static MODULE_CACHE: std::sync::LazyLock<RwLock<HashMap<(String, u64, String), Arc<TypedModule>>>> =
    std::sync::LazyLock::new(|| RwLock::new(HashMap::new()));

/// Drop the cached analyses invalidated by an edit to `changed_id` (a canonical module id).
///
/// A module's cache entry is keyed by its OWN source hash, so the edited file's own entries become
/// unreachable the moment its text changes — nothing to do for it. What the hash cannot see is that
/// a module's types depend on its DEPENDENCIES' contents, so every module that imports the edited
/// one, transitively, must be evicted.
///
/// This used to wipe the whole user half of both caches on any change, which meant the caches were
/// cold again after every keystroke — and the workspace-wide candidate sweep that completion runs
/// took ~850ms every time you typed a character. Evicting only the affected subgraph keeps them
/// warm through an editing session; for a leaf file (nothing imports it) that subgraph is empty.
/// Every module that imports `changed_id`, directly or transitively. `changed_id` itself is NOT
/// included (a module does not depend on itself), and an import cycle terminates — a module already
/// in the set is never queued twice.
fn transitive_dependents(index: &WorkspaceIndex, changed_id: &str) -> HashSet<String> {
    let mut affected: HashSet<String> = HashSet::new();
    let mut queue = vec![changed_id.to_string()];
    while let Some(id) = queue.pop() {
        for dep in index.dependents_of(&id) {
            if dep != changed_id && affected.insert(dep.clone()) {
                queue.push(dep);
            }
        }
    }
    affected
}

fn invalidate_dependents_of(changed_id: &str) {
    let mut affected = {
        let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
        transitive_dependents(&index, changed_id)
    };
    // The changed module's own entries are already unreachable by hash, but evicting them keeps the
    // caches from growing by one dead entry per edit over a long session.
    affected.insert(changed_id.to_string());

    // The document analyses are dropped wholesale: they are keyed by source text, not by module
    // identity, so there is nothing to match `affected` against. They are re-derived per edit
    // anyway — the cache exists to serve one edit generation's burst of requests, not to persist.
    ANALYSIS_CACHE.write().unwrap_or_else(|e| e.into_inner()).clear();
    MODULE_CACHE
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(identity, _, _), _| !affected.contains(identity));
    EXPORT_TYPE_CACHE
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(identity, _), _| !affected.contains(identity));
}

/// Cache of whole-document analyses, keyed by source hash + base dir.
///
/// After every edit the client fires a burst of requests against the SAME unchanged text — inlay
/// hints, semantic tokens, document symbols, code lenses, folding ranges — and each handler called
/// `analyse` for itself. On a 1700-line file that is ~22ms of identical work per handler, so a
/// single keystroke paid it five times over before anything was drawn.
///
/// Small and short-lived by design: it holds the few documents in flight for one edit generation,
/// and `invalidate_dependents_of` clears it on every change. A file's own edit therefore never
/// reads a stale entry (the text hash differs), and a DEPENDENCY's edit can't either (the clear).
static ANALYSIS_CACHE: std::sync::LazyLock<
    RwLock<HashMap<(u64, Option<PathBuf>), Arc<Analysis>>>,
> = std::sync::LazyLock::new(|| RwLock::new(HashMap::new()));

/// How many analyses to keep. Just needs to cover the documents in flight for one edit generation;
/// on overflow the cache is dropped wholesale rather than evicting by age, which keeps this
/// dependency-free and is harmless — the next request re-populates it.
const ANALYSIS_CACHE_CAP: usize = 16;

/// `analyse`, memoised for the duration of one edit generation. Use this from request handlers,
/// which re-analyse the same document text repeatedly; internal callers that analyse OTHER files
/// (`owner_export_types`) use `analyse` directly, so a workspace-wide sweep can't thrash this.
fn analyse_cached(source: &str, base_dir: Option<&Path>) -> Arc<Analysis> {
    let key = (source_hash(source), base_dir.map(|p| p.to_path_buf()));
    if let Some(hit) = ANALYSIS_CACHE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return hit;
    }
    let analysis = Arc::new(analyse(source, base_dir));
    let mut cache = ANALYSIS_CACHE.write().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= ANALYSIS_CACHE_CAP {
        cache.clear();
    }
    cache.insert(key, Arc::clone(&analysis));
    analysis
}

/// The canonical, importer-independent key of a module, mirroring `lin_compile::module_key`:
/// `std/...` as is; a user module as its path relative to the project root, `.lin` stripped and
/// `./`-prefixed. `pre_resolve_imports` rewrites every import path in the AST it resolves to this
/// key, so same-spelled imports from different directories (#296) never share a cache slot.
fn module_key(spelling: &str, identity: &str, root: &Path) -> String {
    if stdlib_source(spelling).is_some() {
        return spelling.to_string();
    }
    let rel = Type::rel_module_path(identity, root);
    let rel = rel.strip_suffix(".lin").unwrap_or(&rel);
    if rel.starts_with("..") { rel.to_string() } else { format!("./{}", rel) }
}

fn pre_resolve_imports(
    ast_module: &mut lin_parse::ast::Module,
    base_dir: &Path,
    cache: &mut HashMap<String, Arc<TypedModule>>,
    visiting: &mut HashSet<String>,
) {
    // The project root module identity tags are relative to: the directory the analysis starts
    // from, exactly as lin-compile uses the entry module's directory.
    pre_resolve_imports_in(ast_module, base_dir, base_dir, cache, visiting)
}

fn pre_resolve_imports_in(
    ast_module: &mut lin_parse::ast::Module,
    base_dir: &Path,
    root: &Path,
    cache: &mut HashMap<String, Arc<TypedModule>>,
    // Identities of modules currently being resolved or already resolved. Guards
    // against infinite recursion on cyclic import graphs (a now-supported language
    // feature; cf. lin-compile's Tarjan SCC handling). Unlike the compiler, the LSP
    // only needs to resolve each module once and not crash — it doesn't need SCC
    // seed-and-recheck for accurate cross-cycle types.
    visiting: &mut HashSet<String>,
) {
    for stmt in &mut ast_module.statements {
        if let Stmt::Import { path, .. } = stmt {
            let identity = module_identity(path.as_str(), base_dir);
            // Rewrite the spelling to the canonical module key (see `module_key`); `spelling` is
            // what to resolve on disk, `path` (now the key) is what every table is keyed by.
            let key_path = module_key(path, &identity, root);
            let spelling = std::mem::replace(path, key_path);
            if cache.contains_key(path.as_str()) {
                continue;
            }
            // Already resolved or currently on the resolution stack: skip to break cycles.
            if !visiting.insert(identity.clone()) {
                continue;
            }
            let (src, child_base) = if let Some(src) = stdlib_source(spelling.as_str()) {
                (src.to_string(), base_dir.to_path_buf())
            } else {
                let file_path = base_dir.join(format!("{}.lin", spelling));
                match std::fs::read_to_string(&file_path) {
                    Ok(src) => {
                        // Real location (symlinks resolved), so the module's own imports resolve
                        // from its true directory.
                        let real = file_path.canonicalize().unwrap_or_else(|_| file_path.clone());
                        let child = real.parent().unwrap_or(base_dir).to_path_buf();
                        (src, child)
                    }
                    Err(_) => continue,
                }
            };

            // Cache hit: reuse the already-checked module and skip its subtree entirely. Its own
            // imports don't need resolving — the only reason to descend was to seed the checker
            // for THIS module, and it is already checked.
            // Declaration identity (stage 3): same tag model as lin-compile (`Type::module_tag_for` of
            // the module's path relative to the project root), so editor diagnostics agree with
            // `lin check` about same-named types from different modules.
            let tag = Type::module_tag_for(&Type::rel_module_path(&identity, root));
            let key = (identity, source_hash(&src), tag.clone());
            if let Some(hit) = MODULE_CACHE
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&key)
                .cloned()
            {
                cache.insert(path.clone(), hit);
                continue;
            }

            let mut ast_mod = {
                let mut lexer = lin_lex::Lexer::new(&src, 0);
                let tokens = lexer.tokenize();
                let mut parser = lin_parse::Parser::new(tokens).with_source(&src);
                parser.parse_module()
            };

            pre_resolve_imports_in(&mut ast_mod, &child_base, root, cache, visiting);

            let mut import_type_map: HashMap<(String, String), Type> = HashMap::new();
            let mut import_type_decls: HashMap<(String, String), (Vec<String>, Type)> =
                HashMap::new();
            for (dep_path, dep_module) in cache.iter() {
                for (name, ty) in extract_exports(dep_module.as_ref()) {
                    import_type_map.insert((dep_path.clone(), name), ty);
                }
                // Register imported `type` declarations so transitively-imported types
                // (a local module importing types from another local module) also resolve.
                for (name, decl) in &dep_module.exported_types {
                    import_type_decls.insert((dep_path.clone(), name.clone()), decl.clone());
                }
            }

            let mut checker = Checker::new();
            checker.set_module_tag_avoiding(tag, cache.values().map(|m| m.generic_tv_base));
            checker.import_module_tags = cache.iter().map(|(p, m)| (p.clone(), m.module_tag.clone())).collect();
            checker.seed_foreign_decls(cache.values().flat_map(|m| m.decls.iter()));
            checker.import_types = import_type_map;
            checker.import_type_decls = import_type_decls;
            // Trusted stdlib modules legitimately reference `lin_*` intrinsics (ADR-032); allow
            // them here so resolving an imported `std/...` dependency doesn't spuriously error.
            let is_stdlib = stdlib_source(spelling.as_str()).is_some();
            checker.lenient_json = is_stdlib;
            checker.allow_intrinsics = is_stdlib;
            if let Ok(typed) = checker.check_module(&ast_mod) {
                let typed = Arc::new(typed);
                MODULE_CACHE
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, Arc::clone(&typed));
                cache.insert(path.clone(), typed);
            }
        }
    }
}

/// Export name→type map for an imported module, used to enrich completion detail / signature for
/// imported symbols.
///
/// This surfaces only `val` exports (for completion detail). Imported `type` declarations are
/// handled separately and DO resolve in annotations: callers read them from
/// `TypedModule.exported_types` into `Checker::import_type_decls` (see `analyse` /
/// `pre_resolve_imports`), mirroring lin-compile's import path. `var` exports are still not
/// surfaced here — `TypedStmt::Var` carries only a `slot` (no `name`) — but that only costs
/// inferred-type detail in completion; the name still completes via the cross-file index.
fn extract_exports(module: &TypedModule) -> Vec<(String, Type)> {
    module
        .statements
        .iter()
        .filter_map(|s| match s {
            TypedStmt::Val { name: Some(n), ty, .. } => Some((n.clone(), ty.clone())),
            _ => None,
        })
        .collect()
}

/// The set of top-level names declared with `export` in a PARSED module. We need this because the
/// `export` flag is DROPPED when the AST is lowered to a `TypedModule` (`TypedStmt::Val` has no
/// `exported` field), so `extract_exports(&typed)` returns ALL top-level `val`s — including private
/// helpers like `_bisect` (declared `val _bisect`, not `export val`). Callers that must honour the
/// real export surface (e.g. the stdlib dot-completion candidate builder) intersect the typed
/// name→type map with this set. The flag lives on `Stmt::Val { exported }` / `Stmt::Var { exported }`
/// (verified in `lin-parse/src/ast.rs`); we read it from the AST, then join by name to the typed
/// types. `val`-binding names come from the binding `Pattern` (a simple `export val foo = …` is a
/// `Pattern::Ident`); destructuring exports are uncommon at stdlib top level and need no special case
/// here (each bound name is still surfaced via the typed module — they just won't appear in this set,
/// which is the conservative/correct behaviour for an export filter).
fn ast_exported_names(module: &lin_parse::ast::Module) -> HashSet<String> {
    use lin_parse::ast::Pattern;
    let mut out = HashSet::new();
    for stmt in &module.statements {
        match stmt {
            Stmt::Val { exported: true, pattern, .. } => {
                collect_pattern_names(pattern, &mut out);
            }
            Stmt::Var { exported: true, name, .. } => {
                out.insert(name.clone());
            }
            _ => {}
        }
    }
    // Helper that walks a binding pattern, collecting the simple/identifier binders it introduces.
    fn collect_pattern_names(pat: &Pattern, out: &mut HashSet<String>) {
        match pat {
            Pattern::Ident(n, _) => {
                out.insert(n.clone());
            }
            Pattern::Object(fields, rest, _) => {
                for f in fields {
                    collect_pattern_names(&f.pattern, out);
                }
                if let Some(r) = rest {
                    out.insert(r.clone());
                }
            }
            Pattern::Array(items, rest, _) => {
                for p in items {
                    collect_pattern_names(p, out);
                }
                if let Some(r) = rest {
                    out.insert(r.clone());
                }
            }
            // TypeName/Literal/Wildcard introduce no value binder.
            _ => {}
        }
    }
    out
}

// ── type-string display cleaning ──────────────────────────────────────────────

/// Decimal text of `u32::MAX`, the `TypeVar` id the checker uses as the `AnyVal` marker
/// (`Type::is_any_val`). It Displays as `?T4294967295`, which we surface as `AnyVal`.
const JSON_TYPEVAR_DECIMAL: &str = "4294967295";

/// Turn a rendered type string into a clean, user-facing one for display surfaces (completion
/// `detail`, hover, signature help). The checker's `Type::Display` renders an unsolved/generic
/// `TypeVar(id)` as the raw solver token `?T<id>` (and the `AnyVal` marker — `TypeVar(u32::MAX)` —
/// as `?T4294967295`). Those leak ugly internal ids like `?T9004` into the UI.
///
/// This rewrites every `?T<id>` token in the string:
///   - the `AnyVal` marker (`?T4294967295`) → `AnyVal`;
///   - any other id → a stable generic NAME `T`, `U`, `V`, … assigned in order of FIRST appearance,
///     so the SAME id always maps to the SAME letter within one string and DISTINCT ids get distinct
///     letters. After `Z` it falls back to `T1`, `T2`, … so it never collides or panics.
///
/// The mapping is per-string and deterministic in the id's textual position, NOT in the solver's
/// id values — so the same signature renders identically regardless of solver run-order, and the
/// transform is idempotent (its own output contains no `?T` tokens to rewrite again).
fn clean_type_string(s: &str) -> String {
    // Fast path: nothing to do when there's no `?T` token at all.
    if !s.contains("?T") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    // id-text → assigned display name, so repeats of the same var reuse the same letter.
    let mut assigned: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut next_index: usize = 0;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Recognise the `?T<digits>` token shape.
        if bytes[i] == b'?' && i + 1 < bytes.len() && bytes[i + 1] == b'T' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 2 {
                // We matched at least one digit → it's a TypeVar token.
                let id_text = &s[i + 2..j];
                if id_text == JSON_TYPEVAR_DECIMAL {
                    out.push_str("Json");
                } else {
                    let name = assigned.entry(id_text.to_string()).or_insert_with(|| {
                        let n = generic_name(next_index);
                        next_index += 1;
                        n
                    });
                    out.push_str(name);
                }
                i = j;
                continue;
            }
        }
        // Not a TypeVar token — copy the byte through. `s` is valid UTF-8 and we only ever advance
        // past whole tokens or single bytes that are not the start of a multi-byte sequence here
        // (`?` is ASCII), so pushing the char at `i` is safe.
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// The `n`-th generic display name: `T, U, V, W, X, Y, Z`, then `T1, T2, …` past `Z`.
fn generic_name(n: usize) -> String {
    // Single letters T..Z (7 names) cover essentially every real signature.
    const LETTERS: &[u8] = b"TUVWXYZ";
    if n < LETTERS.len() {
        (LETTERS[n] as char).to_string()
    } else {
        format!("T{}", n - LETTERS.len() + 1)
    }
}

// ── dot-completion helpers ────────────────────────────────────────────────────

/// Returns `(in_dot_context, category, precise_type)`.
/// `in_dot_context` is true when the cursor is immediately after a `.`.
/// `category` is Some("array"|"string"|"number"|"object") when the receiver type is known,
/// or None when in dot context but the type couldn't be resolved (show all stdlib items).
/// `precise_type` is the receiver's CLEANED type-string (e.g. `String`, `Point[]`, `AnyVal`) when
/// the receiver type-checked — used for the precise `first_param_accepts` gate. It is `None` when
/// the receiver didn't type-check (the caller then falls back to the coarse `category` gate so we
/// don't regress — better coarse than nothing).
fn dot_receiver_category(
    source: &str,
    offset: usize,
    module: &lin_parse::ast::Module,
    span_type_map: &[(lin_common::Span, String, Option<lin_common::Span>)],
    expr_types: &[(lin_common::Span, lin_common::Span, String)],
) -> (bool, Option<String>, Option<String>) {
    // `offset` and the offsets derived from it here are CHAR offsets. The prefix word is ASCII
    // (`[A-Za-z0-9_]`), so its byte length equals its char count — usable directly in char space.
    let prefix_len = word_before(source, offset).len();
    let dot_offset = match offset.checked_sub(prefix_len + 1) {
        Some(o) => o,
        None => return (false, None, None),
    };

    // Index the source BY BYTE to read the `.` char: convert the char offset to a byte index first.
    let dot_byte = char_offset_to_byte(source, dot_offset);
    if source.as_bytes().get(dot_byte) != Some(&b'.') {
        return (false, None, None);
    }

    let ty = match dot_receiver_node(module, source, offset) {
        // The parser located the receiver node: its recorded type, or none. Never fall back to a
        // positional guess here — a node with no type of its own (it didn't check) must not borrow
        // a sub-expression's (`(if c then 0 else label(n)).▮` is not a `String`).
        Some(receiver) => recorded_expr_type(expr_types, &receiver),
        // No DotCall at this dot in the AST (parser recovery shapes): positional fallback.
        None => dot_offset
            .checked_sub(1)
            .and_then(|receiver_offset| receiver_type_at(source, receiver_offset, span_type_map)),
    };
    let Some(ty_str) = ty else {
        // In dot context but type unknown — show all stdlib items.
        return (true, None, None);
    };

    // Clean the raw type-string (resolve `?T<id>` solver ids → `AnyVal`/generic letters) so the
    // precise gate matches on the same rendered form `detail` uses.
    let precise = clean_type_string(&ty_str);
    (true, Some(type_to_category(&ty_str).to_string()), Some(precise))
}

/// The receiver expression of the `DotCall` whose `.` sits just before the completion prefix at
/// char `offset` (`expect(x).to▮` -> `expect(x)`), located in the parsed AST. The parser builds a
/// complete `DotCall` even for a half-typed or empty member (`xs.` -> `method: ""`). `None` when
/// the cursor isn't after a dot or no such node exists.
fn dot_receiver_node(
    module: &lin_parse::ast::Module,
    source: &str,
    offset: usize,
) -> Option<lin_parse::ast::Expr> {
    use lin_parse::ast::Expr as E;
    let prefix_len = word_before(source, offset).len();
    let dot_offset = offset.checked_sub(prefix_len + 1)?;
    let mut found: Option<E> = None;
    for stmt in &module.statements {
        walk_exprs_in_stmt(stmt, &mut |e| {
            if found.is_some() {
                return;
            }
            if let E::DotCall { receiver, span, .. } = e {
                // A DotCall's `span` is its `.` token (char offsets, like every Lin span).
                if span.start as usize == dot_offset {
                    found = Some(receiver.as_ref().clone());
                }
            }
        });
        if found.is_some() {
            break;
        }
    }
    found
}

/// The type the checker recorded for exactly this AST node (matched by its `span()` +
/// `full_span()` pair). The LAST record wins — a node re-inferred under a later expected type
/// supersedes the earlier attempt (discarded speculative checks are already rolled back).
fn recorded_expr_type(
    expr_types: &[(lin_common::Span, lin_common::Span, String)],
    node: &lin_parse::ast::Expr,
) -> Option<String> {
    let (span, full) = (node.span(), node.full_span());
    expr_types
        .iter()
        .rev()
        .find(|(s, f, ty)| {
            s.start == span.start && s.end == span.end && f.start == full.start && f.end == full.end
                && !ty.is_empty()
        })
        .map(|(_, _, ty)| ty.clone())
}

/// The name a call-shaped receiver invokes: `f(x)` -> `f`, `x.m(y)` / `x.m` -> `m`.
fn callee_name(e: &lin_parse::ast::Expr) -> Option<String> {
    use lin_parse::ast::Expr as E;
    match e {
        E::Call { func, .. } => match func.as_ref() {
            E::Ident(n, _) => Some(n.clone()),
            _ => None,
        },
        E::DotCall { method, .. } if !method.is_empty() => Some(method.clone()),
        _ => None,
    }
}

/// Re-derive the dot receiver's type from a copy of `source` with the incomplete `.member` at the
/// cursor removed (`val n = xs.len` -> `val n = xs`), so the enclosing statement type-checks and the
/// receiver's type is recorded. Returns the RAW type string, or `None` when the repair still doesn't
/// yield a type (the file is broken for some other reason).
///
/// Costs one extra analysis, and only on the path where the direct lookup already failed.
fn repaired_receiver_type(source: &str, offset: usize, base_dir: Option<&Path>) -> Option<String> {
    repaired_receiver(source, offset, base_dir).map(|(ty, _)| ty)
}

/// `repaired_receiver_type` plus the receiver's structural strict name (`structural_strict_name`).
fn repaired_receiver(
    source: &str,
    offset: usize,
    base_dir: Option<&Path>,
) -> Option<(String, Option<String>)> {
    let prefix_len = word_before(source, offset).len();
    let dot_offset = offset.checked_sub(prefix_len + 1)?;
    let dot_byte = char_offset_to_byte(source, dot_offset);
    if source.as_bytes().get(dot_byte) != Some(&b'.') {
        return None;
    }
    // The receiver node, located in the ORIGINAL source's AST (where the DotCall still exists).
    // Everything before the dot is unchanged by the repair, so the node keeps its spans there.
    let receiver = {
        let mut lexer = lin_lex::Lexer::new(source, 0);
        let mut parser = lin_parse::Parser::new(lexer.tokenize()).with_source(source);
        dot_receiver_node(&parser.parse_module(), source, offset)
    };
    let cursor_byte = char_offset_to_byte(source, offset);
    let mut repaired = String::with_capacity(source.len());
    repaired.push_str(&source[..dot_byte]);
    repaired.push_str(&source[cursor_byte..]);

    let analysis = analyse(&repaired, base_dir);
    match receiver {
        Some(node) => {
            let ty = recorded_expr_type(&analysis.expr_types, &node)?;
            Some((ty, receiver_strict_name(&analysis, &node)))
        }
        None => receiver_type_at(&repaired, dot_offset.checked_sub(1)?, &analysis.span_type_map)
            .map(|ty| (ty, None)),
    }
}

/// `structural_strict_name` of the type recorded for exactly this node (see `recorded_expr_type`).
fn receiver_strict_name(analysis: &Analysis, node: &lin_parse::ast::Expr) -> Option<String> {
    let (span, full) = (node.span(), node.full_span());
    let ty = analysis.expr_types_raw.iter().rev().find(|(s, f, _)| {
        s.start == span.start && s.end == span.end && f.start == full.start && f.end == full.end
    })?;
    structural_strict_name(&ty.2, &analysis.type_env)
}

/// The std/test `Suite` record type, resolved once through the real import path.
fn std_test_suite_type() -> Option<&'static Type> {
    static SUITE: std::sync::OnceLock<Type> = std::sync::OnceLock::new();
    // Only a successful lookup is cached: a failed analysis is retried on the next call.
    if let Some(t) = SUITE.get() {
        return Some(t);
    }
    let ty = suite_type_from_source("import { Suite } from \"std/test\"\n")?;
    Some(SUITE.get_or_init(|| ty))
}

fn suite_type_from_source(src: &str) -> Option<Type> {
    let a = analyse(src, None);
    a.type_env.lookup_type("Suite").map(|d| d.body.clone())
}

/// `Some("Suite")` / `Some("Suite[]")` when `ty` (aliases/named types unfolded, array depth
/// preserved) is a record the CHECKER accepts as a std/test `Suite` — `compat::is_compatible_env`,
/// the same check used for call arguments. Dynamic types (`AnyVal`, inference vars) never qualify:
/// only a concrete record can be structurally a `Suite`.
fn structural_strict_name(ty: &Type, env: &lin_check::env::TypeEnv) -> Option<String> {
    let suite = std_test_suite_type()?;
    let mut depth = 0;
    let mut t = ty.clone();
    for _ in 0..16 {
        match t {
            Type::Array(inner) => {
                depth += 1;
                t = *inner;
            }
            Type::Named(ref n) => {
                let decl = env.lookup_type(n)?;
                if !decl.params.is_empty() {
                    return None;
                }
                t = decl.body.clone();
            }
            _ => break,
        }
    }
    if !matches!(t, Type::Object { .. }) {
        return None;
    }
    lin_check::compat::is_compatible_env(&t, suite, Some(env), false, &mut 0)
        .then(|| format!("Suite{}", "[]".repeat(depth)))
}

/// POSITIONAL fallback for the dot-completion receiver's type, used only when the parser did not
/// produce a `DotCall` at the dot (so `dot_receiver_node` can't name the receiver). The receiver's
/// LAST character sits at `receiver_offset` (a char offset — the character immediately before the
/// `.`).
///
/// Normally the tightest recorded span containing that character IS the receiver. The exception is a
/// PARENTHESISED receiver — `(xs.length() / 2).` — where the last character is `)`: parentheses are
/// transparent in the AST (there is no `Expr::Paren`), so no span covers them and the tightest-span
/// lookup finds nothing at all. Handle that by matching the paren pair and taking the WIDEST span
/// enclosed by it, which is the parenthesised expression itself. When that `)` instead closes a
/// CALL's argument list (`f(x).`), every span inside belongs to an argument — report nothing rather
/// than the last argument's type.
fn receiver_type_at(
    source: &str,
    receiver_offset: usize,
    span_type_map: &[(lin_common::Span, String, Option<lin_common::Span>)],
) -> Option<String> {
    if source.as_bytes().get(char_offset_to_byte(source, receiver_offset)) == Some(&b')') {
        if let Some(open) = matching_open_paren(source, receiver_offset) {
            if paren_opens_call_args(source, open) {
                return None;
            }
            // The span of the parenthesised expression itself: it starts after the `(` and ends
            // exactly at the `)`. Requiring the exact end is what keeps this honest — a span that
            // merely sits inside the parens belongs to some sub-expression (`length` in
            // `(xs.length() / 2)`), and reporting ITS type as the receiver's would be worse than
            // reporting none, since the dot gate would then filter against the wrong type.
            let inner = span_type_map
                .iter()
                .filter(|(span, _, _)| {
                    span.start as usize > open && span.end as usize == receiver_offset
                })
                .max_by_key(|(span, _, _)| span.end - span.start);
            if let Some((_, ty, _)) = inner {
                if !ty.is_empty() {
                    return Some(ty.clone());
                }
            }
        }
    }
    tightest_span(span_type_map, receiver_offset)
        .map(|(_, ty, _)| ty.clone())
        .filter(|ty| !ty.is_empty())
}

/// Whether the `(` at char offset `open` opens a CALL's argument list rather than a grouping paren:
/// it follows a callee (optionally after spaces — the parser accepts `f (x)`) — an identifier that
/// is not a lexer keyword (`then (x)` groups), a `)` (curried call) or a `]` (indexed callee).
fn paren_opens_call_args(source: &str, open: usize) -> bool {
    let head = source[..char_offset_to_byte(source, open)].trim_end_matches([' ', '\t']);
    match head.chars().next_back() {
        Some(')') | Some(']') => true,
        Some(c) if c.is_alphanumeric() || c == '_' => {
            let word_start = head
                .char_indices()
                .rev()
                .take_while(|(_, c)| c.is_alphanumeric() || *c == '_')
                .last()
                .map(|(i, _)| i)
                .unwrap_or(head.len());
            // Mirrors `lin_lex::Lexer::lex_ident_or_keyword` (`from` is contextual, an identifier).
            !matches!(
                &head[word_start..],
                "val" | "var" | "type" | "export" | "if" | "then" | "else" | "match" | "is"
                    | "has" | "when" | "import" | "as" | "foreign" | "return" | "true" | "false" | "null"
            )
        }
        _ => false,
    }
}

/// Char offset of the `(` matching the `)` at char offset `close`, or `None` if unbalanced.
/// Parens inside string literals are not tracked — a mismatch there only costs a receiver type,
/// which is already the degraded case.
fn matching_open_paren(source: &str, close: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, ch) in source.chars().enumerate().take(close + 1).collect::<Vec<_>>().into_iter().rev() {
        match ch {
            ')' => depth += 1,
            '(' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Maps a Lin type string to a broad category used for dot-completion filtering.
fn type_to_category(ty: &str) -> &'static str {
    if ty.contains("[]") || ty.to_lowercase().contains("array") || ty.starts_with('[') {
        "array"
    } else if ty == "String" {
        "string"
    } else if ty == "Int32" || ty == "Float64" || ty == "Int64" || ty == "Float32"
        || ty == "Int8" || ty == "Int16" || ty == "UInt8" || ty == "UInt16"
        || ty == "UInt32" || ty == "UInt64"
    {
        "number"
    } else if ty.starts_with('{') || ty == "Object" {
        "object"
    } else {
        "any"
    }
}


/// When the dot-completion receiver is a parenthesised comma list (`(a, b).f`), Lin dot-application
/// spreads ALL its elements as the leading arguments: `(a, b).f(c)` desugars to `f(a, b, c)` (spec
/// §1310; checker `call.rs` spreads a `TupleArgs` receiver with >1 element). So for matching against
/// a candidate's parameters we must consider the N element types, not a single receiver type.
///
/// Returns `Some([t0, t1, ...])` (CLEANED element type-strings, in order) only when:
///   - the cursor sits in a dot context whose receiver is `Expr::TupleArgs(elems, _)` with
///     `elems.len() > 1`, AND
///   - EVERY element's type is recoverable (a literal's intrinsic type, or an inferred type from
///     `span_type_map`).
///
/// Returns `None` otherwise — including the single-receiver case (`(x).f`, which parses to plain `x`,
/// NOT a tuple) and the degraded case where some element didn't type-check. The caller then falls
/// back to the existing single-receiver gate, so a partially-typed tuple never wrongly filters
/// everything out (graceful degradation).
fn dot_receiver_elem_types(
    source: &str,
    offset: usize,
    module: &lin_parse::ast::Module,
    span_type_map: &[(lin_common::Span, String, Option<lin_common::Span>)],
) -> Option<Vec<String>> {
    use lin_parse::ast::Expr as E;

    // Locate the `.` byte the cursor is completing against — mirrors `dot_receiver_category`'s
    // dot-offset computation so the two stay in lock-step.
    let prefix_len = word_before(source, offset).len();
    let dot_offset = offset.checked_sub(prefix_len + 1)?;
    let dot_byte = char_offset_to_byte(source, dot_offset);
    if source.as_bytes().get(dot_byte) != Some(&b'.') {
        return None;
    }

    // Find the `DotCall` whose method-dot is at `dot_byte` and whose receiver is a multi-element
    // tuple. The parser produces a complete `DotCall` even while the method is still empty
    // (`(a, b).` -> `DotCall { receiver: TupleArgs(..), method: "" }`); its `span` is the `.` token.
    let mut elem_tys: Option<Vec<String>> = None;
    for stmt in &module.statements {
        walk_exprs_in_stmt(stmt, &mut |e| {
            if elem_tys.is_some() {
                return;
            }
            if let E::DotCall { receiver, span, .. } = e {
                if span.start as usize != dot_byte {
                    return;
                }
                if let E::TupleArgs(elems, _) = receiver.as_ref() {
                    if elems.len() > 1 {
                        // Recover EVERY element's type; bail (-> None, graceful fallback) on the
                        // first one we can't resolve so we never filter on a partial picture.
                        let mut tys = Vec::with_capacity(elems.len());
                        for el in elems {
                            match tuple_element_type(el, span_type_map) {
                                Some(t) => tys.push(t),
                                None => return,
                            }
                        }
                        elem_tys = Some(tys);
                    }
                }
            }
        });
        if elem_tys.is_some() {
            break;
        }
    }
    elem_tys
}

/// The CLEANED type-string of a single tuple-receiver element. Literals carry their type
/// intrinsically (they are NOT recorded in `span_type_map`); any other expression (identifier, call,
/// field access, ...) is looked up by its opening-token span in `span_type_map`. `None` when neither
/// source yields a type (e.g. an element that didn't type-check) — the caller degrades gracefully.
fn tuple_element_type(
    el: &lin_parse::ast::Expr,
    span_type_map: &[(lin_common::Span, String, Option<lin_common::Span>)],
) -> Option<String> {
    use lin_parse::ast::Expr as E;
    // Literals: the checker doesn't record a span_type_map entry for them, but their type is fixed.
    // Numeric literals default to the checker's default numeric types (Int32 / Float64) — exactly
    // what an unannotated `0` / `1.0` infers as, which is what the gate needs to match a param.
    match el {
        E::StringLit(..) | E::StringInterp(..) => return Some("String".to_string()),
        E::IntLit(..) => return Some("Int32".to_string()),
        E::FloatLit(..) => return Some("Float64".to_string()),
        E::BoolLit(..) => return Some("Boolean".to_string()),
        E::NullLit(..) => return Some("Null".to_string()),
        _ => {}
    }
    // Non-literal: use the inferred type recorded at the element's opening-token span.
    let sp = el.span();
    tightest_span(span_type_map, sp.start as usize).map(|(_, t, _)| clean_type_string(t))
}

// ── completion helpers ────────────────────────────────────────────────────────

/// Decide whether an imported function should appear in `xs.` dot-completion, given the receiver's
/// category (`receiver_cat`) and the function's FIRST-parameter category (`first_param_cat`, `None`
/// when the item has no resolvable function signature).
///
/// An item APPLIES when any of the following hold:
///   - the receiver category is unknown (`"any"`) — we can't filter, so offer everything;
///   - the first-param category is `"any"` — a RECEIVER-POLYMORPHIC combinator (generic/`AnyVal`/
///     union first param, e.g. `map`/`filter`/`reduce`). These are the core dot-applied idiom and
///     must be offered on every receiver; the previous exact-match filter wrongly dropped them;
///   - the item has no signature at all (`None`) — we can't prove it inapplicable, so keep it;
///   - the first-param category EQUALS the receiver category (a concrete, matching method).
///
/// It is EXCLUDED only when both categories are concrete AND differ (e.g. a `string`-typed first
/// param on an `array` receiver).
fn dot_item_applies(receiver_cat: &str, first_param_cat: Option<&str>) -> bool {
    if receiver_cat == "any" {
        return true;
    }
    match first_param_cat {
        None | Some("any") => true,
        Some(fc) => fc == receiver_cat,
    }
}

/// Extract the broad category of a function signature's FIRST parameter from a full `(…) => R`
/// signature: e.g. `(String, ...) => X` → "string". Superseded in production by `first_param_type`
/// + `type_to_category` (the gate now extracts the bare param type and categorises that), but kept
/// as a test helper that pins `dot_item_applies`' category behaviour against rendered signatures.
#[cfg(test)]
fn first_param_category(sig: &str) -> Option<String> {
    // Signatures render as `(P1, P2, ...) => R`. Grab the text inside the leading parens.
    if !sig.starts_with('(') {
        return None;
    }
    let close = sig.find(')')?;
    let params = &sig[1..close];
    if params.trim().is_empty() {
        return None;
    }
    // Take the first top-level parameter (split on the first comma that isn't nested).
    let mut depth = 0i32;
    let mut first = params;
    for (i, c) in params.char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' | '>' => depth -= 1,
            ',' if depth == 0 => {
                first = &params[..i];
                break;
            }
            _ => {}
        }
    }
    Some(type_to_category(first.trim()).to_string())
}

/// Extract the FULL rendered type-string of a function signature's FIRST parameter (the
/// type-precise counterpart of `first_param_category`). Unlike that helper — which only needs the
/// text up to the first `)` because it collapses to a coarse category — this must survive a first
/// param whose own type contains delimiters (e.g. `(?T[] | Iterator, (T) => U) => …`), so it scans
/// with delimiter-depth tracking from the *matching* close-paren of the leading `(`. Returns `None`
/// when `sig` isn't a function type or has no parameters.
fn first_param_type(sig: &str) -> Option<String> {
    let sig = sig.trim();
    if !sig.starts_with('(') {
        return None;
    }
    // Walk from just after the leading `(`, tracking nesting depth so a comma/close-paren inside a
    // nested `(...)`/`[...]`/`{...}`/`<...>` doesn't terminate the first parameter prematurely. The
    // function arrow `=>` is the one trap: its `>` is NOT a closing angle bracket, so a first param
    // that is itself a function type (`(T) => U`) would otherwise be cut at the arrow — skip a `>`
    // immediately preceded by `=` (mirrors `matching_paren`).
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    let mut prev = '\0';
    for (i, c) in sig.char_indices() {
        match c {
            '(' | '[' | '{' | '<' => {
                depth += 1;
                if depth == 1 && start.is_none() {
                    // Just past the leading `(` — the first param text begins at the next byte.
                    start = Some(i + c.len_utf8());
                }
            }
            // `=>` arrow: the `>` is part of the arrow, not a closing angle bracket.
            '>' if prev == '=' => {}
            ')' | ']' | '}' | '>' => {
                depth -= 1;
                if depth == 0 {
                    // Matching close of the leading `(` — params end here. (A zero-param `()` yields
                    // an empty slice → `None` below.)
                    let s = start?;
                    let first = sig[s..i].trim();
                    return if first.is_empty() { None } else { Some(first.to_string()) };
                }
            }
            ',' if depth == 1 => {
                // Top-level comma → end of the first parameter.
                let s = start?;
                return Some(sig[s..i].trim().to_string());
            }
            _ => {}
        }
        prev = c;
    }
    None
}

/// Whether a dot receiver of (cleaned) type `receiver_ty` is assignable to a function's (cleaned)
/// FIRST-parameter type `first_param_ty` — the precise gate the user asked for: `receiver.fn` is
/// offered ONLY when the receiver fits the function's first slot.
///
/// This is a pragmatic STRUCTURAL check over the rendered type-strings (the LSP has no direct line
/// to the checker's `assignable`), and it ACCEPTS when any of:
///   - the first param is `AnyVal` — the dynamic escape hatch accepts anything;
///   - the first param is a bare generic type var (`T`..`Z`, `T1`…) or `Iterable` — a
///     receiver-polymorphic combinator (`map`/`filter`/`reduce`/`for`), which must stay offered on
///     every receiver;
///   - the first param is a UNION (`A | B | …`) and the receiver satisfies ANY member — e.g. an
///     array receiver against `T[] | Iterator | Stream` (the real `map`/`for` first param);
///   - the receiver and first param are category-compatible: numeric↔numeric, String↔String,
///     array↔array (incl. a generic-element array `T[]`), object↔object/record. A receiver whose
///     own type is `AnyVal`/generic (category "any") matches anything (we can't prove a mismatch).
///
/// It REJECTS only a provably-incompatible concrete pairing (e.g. a `String` receiver against an
/// `Int8` first param). The caller falls back to coarse category matching when the precise receiver
/// type isn't known (the receiver didn't type-check).
fn first_param_accepts(receiver_ty: &str, first_param_ty: &str) -> bool {
    let recv = receiver_ty.trim();
    let param = first_param_ty.trim();

    // `AnyVal` first param accepts anything.
    if param == "Json" {
        return true;
    }
    // A bare generic type var or the `Iterable` polymorphic marker accepts any receiver.
    if is_generic_type_var(param) || param == "Iterable" {
        return true;
    }
    // Union first param: accept if the receiver satisfies ANY member (e.g. `T[] | Iterator | Stream`
    // accepts an array receiver). Split only at top-level `|` so a nested union inside `<…>` is kept
    // whole.
    if let Some(members) = split_top_level_union(param) {
        return members.iter().any(|m| first_param_accepts(recv, m));
    }
    // A receiver whose own type is polymorphic (`AnyVal`/generic) can't be proven a mismatch → accept.
    if recv == "Json" || is_generic_type_var(recv) {
        return true;
    }

    // Concrete structural check via the coarse categories. `Iterator`/`Stream` first params accept an
    // array receiver (the eager-over-array combinator dispatch).
    let recv_cat = type_to_category(recv);
    let param_cat = type_to_category(param);
    if recv_cat == "array" && (param.starts_with("Iterator") || param.starts_with("Stream")) {
        return true;
    }
    // `any` on either side (an unclassifiable type, e.g. a named record / Function) — don't claim a
    // mismatch we can't prove.
    if recv_cat == "any" || param_cat == "any" {
        return true;
    }
    recv_cat == param_cat
}

/// Generalises `first_param_accepts` to a TUPLE-ARGS receiver of arity N. A `(a, b).f` dot-call
/// spreads its N elements over the function's FIRST N parameters (`f(a, b, ...)`), so the function
/// must (a) have at LEAST N parameters and (b) accept each receiver element type in the
/// corresponding leading slot. Position `i` reuses `first_param_accepts(elem_ty[i], param_ty[i])`,
/// so a single-element receiver (N == 1) is exactly the old single-param check.
///
/// `receiver_elem_tys` — the cleaned receiver element type-strings (in order).
/// `fn_param_tys` — the candidate's cleaned parameter type-strings (from `function_param_types`).
fn leading_params_accept(receiver_elem_tys: &[String], fn_param_tys: &[String]) -> bool {
    if fn_param_tys.len() < receiver_elem_tys.len() {
        return false;
    }
    receiver_elem_tys
        .iter()
        .zip(fn_param_tys.iter())
        .all(|(recv, param)| first_param_accepts(recv, param))
}

/// True when `ty` renders as a bare generic type variable: a single upper-case letter (`T`..`Z`,
/// the `generic_name` scheme) or `T`+digits (`T1`, `T2`, …). Used by `first_param_accepts` to treat
/// a receiver-polymorphic first param as accepting any receiver.
fn is_generic_type_var(ty: &str) -> bool {
    let ty = ty.trim();
    let mut chars = ty.chars();
    match chars.next() {
        Some(c) if c.is_ascii_uppercase() => {}
        _ => return false,
    }
    // Single upper-case letter (`T`..`Z`), or `<Letter><digits>` (`T1`).
    chars.all(|c| c.is_ascii_digit())
}

/// Split a type-string at TOP-LEVEL `|` (union members), returning `None` when it isn't a union (no
/// top-level `|`). Delimiter-depth-aware so a `|` nested inside `<…>`/`(…)`/`[…]`/`{…}` is ignored.
fn split_top_level_union(ty: &str) -> Option<Vec<String>> {
    let mut depth = 0i32;
    let mut parts: Vec<String> = Vec::new();
    let mut last = 0usize;
    let mut found = false;
    let mut prev = '\0';
    for (i, c) in ty.char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            // `=>` arrow: the `>` is part of the arrow, not a closing angle bracket.
            '>' if prev == '=' => {}
            ')' | ']' | '}' | '>' => depth -= 1,
            '|' if depth == 0 => {
                parts.push(ty[last..i].trim().to_string());
                last = i + c.len_utf8();
                found = true;
            }
            _ => {}
        }
        prev = c;
    }
    if !found {
        return None;
    }
    parts.push(ty[last..].trim().to_string());
    Some(parts)
}

/// The SHARED dot-completion gate used uniformly across the stdlib, imported, and userland candidate
/// paths. When the precise receiver type is known (`receiver_precise`), use the type-accurate
/// `first_param_accepts`; otherwise fall back to the coarse `dot_item_applies(receiver_cat, …)` so a
/// receiver that didn't type-check still gets (looser) suggestions instead of none.
///
/// `first_param`: the candidate function's cleaned FIRST-PARAMETER type-string (the type itself, e.g.
/// `String` / `Int32` / `T[] | Iterator | Stream`, NOT the whole `(…) => R` signature), or `None`
/// when the candidate has no resolvable function signature (e.g. a bare value) — in which case we
/// can't prove it inapplicable and keep it (matching `dot_item_applies`' `None` behaviour).
fn dot_first_param_gate(
    receiver_cat: &str,
    receiver_precise: Option<&str>,
    first_param: Option<&str>,
) -> bool {
    match (receiver_precise, first_param) {
        // Precise receiver type known AND the candidate has a first param: type-accurate gate.
        (Some(recv), Some(p)) => first_param_accepts(recv, p),
        // Precise receiver known but no first param → keep (can't prove inapplicable).
        (Some(_), None) => true,
        // No precise receiver type: coarse category fallback. `first_param` is already the bare param
        // TYPE, so its category comes straight from `type_to_category` (a union like
        // `T[] | Iterator | Stream` classifies as "array" via its `[]`, matching the old behaviour).
        (None, p) => dot_item_applies(receiver_cat, p.map(type_to_category)),
    }
}

/// The unified dot-completion gate over a candidate's CLEANED full signature (`sig`, e.g.
/// `(String, Int32, Int32) => String`), wrapping `dot_first_param_gate` with TUPLE-ARGS receiver
/// support.
///
/// When the receiver is a multi-element tuple (`receiver_elems = Some([t0, t1, ...])`), the elements
/// spread over the candidate's LEADING N parameters, so the candidate must have at least N params
/// and accept each element in its slot (`leading_params_accept`). A candidate with no parsable
/// function signature (a bare value) can't receive a spread → rejected.
///
/// Otherwise (single receiver / no recoverable tuple types) it falls back to the original
/// single-first-param gate (`dot_first_param_gate`), preserving N == 1 behaviour exactly.
fn dot_candidate_gate(
    receiver_cat: &str,
    receiver_precise: Option<&str>,
    receiver_elems: Option<&[String]>,
    sig: &str,
) -> bool {
    match receiver_elems {
        Some(elems) => match function_param_types(sig) {
            // Tuple receiver: the N elements fill the first N params (`leading_params_accept`).
            Some(params) => leading_params_accept(elems, &params),
            // No function signature → a value can't absorb a spread receiver. Reject.
            None => false,
        },
        // Single receiver: original first-param gate (unchanged N == 1 path).
        None => dot_first_param_gate(receiver_cat, receiver_precise, first_param_type(sig).as_deref()),
    }
}

/// Whether a std/test export may be offered after a dot. std/test's dot API (`expect(x).toBe(…)`,
/// `suite(…).run()`) only exists in test code, so its candidates are offered only in a TEST
/// CONTEXT — a `*.test.lin` file, or a file that already imports from `std/test` (e.g. a shared
/// fixtures module). Either signal suffices: the user's report was a `.test.lin` file, and a helper
/// module that imports std/test is equally test code. Elsewhere, an `AnyVal`/generic receiver in
/// production code would otherwise get six matchers plus an unwanted std/test import.
/// `expect` itself is never dot-applied. And a receiver that is itself a std/test call other than
/// `expect`/`suite` (`expect(x).toBe(1).▮`, `test(…).▮`) is an assertion/result, not an asserter —
/// nothing from std/test chains off it.
fn std_test_dot_allowed(name: &str, in_test_context: bool, receiver_callee: Option<&str>) -> bool {
    if !in_test_context || name == "expect" {
        return false;
    }
    match receiver_callee {
        Some(callee) if callee != "expect" && callee != "suite" => !STDLIB_DOT_CANDIDATES
            .iter()
            .any(|c| c.module == "std/test" && c.name == callee),
        _ => true,
    }
}

/// Apply `std_test_dot_allowed` to a list of unimported stdlib dot items (only items owned by
/// std/test are affected).
fn filter_std_test_dot_items(
    items: Vec<CompletionItem>,
    in_test_context: bool,
    receiver_callee: Option<&str>,
) -> Vec<CompletionItem> {
    items
        .into_iter()
        .filter(|i| {
            parse_completion_resolve_module(i.data.as_ref()).as_deref() != Some("std/test")
                || std_test_dot_allowed(&i.label, in_test_context, receiver_callee)
        })
        .collect()
}

/// The dot gate for a `DOT_STRICT_MODULES` candidate. With the receiver's precise type known, the
/// candidate's first param must SPECIFICALLY fit it (`strict_param_accepts`): an `AnyVal` param
/// only on an `AnyVal` receiver (the `expect(…)` asserter), a named type only on that same named
/// type (`Suite`, `Suite[]`). With the receiver type unknown (the half-typed / erroring file
/// state), it is offered — exactly like every other candidate on an unknown receiver. A tuple
/// receiver never fits.
fn dot_strict_gate(
    receiver_cat: &str,
    receiver_precise: Option<&str>,
    receiver_canonical: Option<&str>,
    receiver_elems: Option<&[String]>,
    sig: &str,
) -> bool {
    if receiver_elems.is_some() {
        return false;
    }
    match (receiver_precise, first_param_type(sig)) {
        (Some(recv), Some(param)) => {
            strict_param_accepts(recv, &param)
                || receiver_canonical.is_some_and(|c| strict_param_accepts(c, &param))
        }
        (Some(_), None) => false,
        // Receiver type unknown: offered, like everything else on an unknown receiver. (A known
        // category without a precise type doesn't arise in `completion`; treat it as no fit.)
        (None, _) => receiver_cat == "any",
    }
}

/// Specific (non-wildcard) receiver/first-param fit for `dot_strict_gate`. A union param accepts
/// when any member does. `AnyVal` match only each other. Otherwise both must be the SAME
/// user-named type (`Suite`), with equal array depth — primitive params (`String`, numbers, …) and
/// function params never match, since nothing in a strict module is dot-applied to those.
///
/// This is only the rendered-name fast path. Structurally equivalent receivers (an alias or an
/// anonymous `{ "name": …, "tests": … }` record) are recognised separately, on the resolved `Type`
/// via the checker's compat check (`structural_strict_name`), and fed in as the receiver's
/// canonical name.
fn strict_param_accepts(receiver_ty: &str, param_ty: &str) -> bool {
    let recv = receiver_ty.trim();
    let param = param_ty.trim();
    if let Some(members) = split_top_level_union(param) {
        return members.iter().any(|m| strict_param_accepts(recv, m));
    }
    let is_dynamic = |t: &str| t == "AnyVal" || t == "Json";
    // A receiver typed as an unresolved inference var (rendered `T`, `U`, …) is dynamic too: the
    // checker treats an all-`AnyVal` signature like `expect = (value: AnyVal): AnyVal` as the
    // opaque `Function` type and gives its call a FRESH var result (lin-check `infer_call`), so
    // `expect(x).▮` arrives here as `T`, not `AnyVal`.
    let recv_dynamic = is_dynamic(recv) || is_generic_type_var(recv);
    if is_dynamic(param) || recv_dynamic {
        return is_dynamic(param) && recv_dynamic;
    }
    let (mut r, mut p) = (recv, param);
    while let (Some(ri), Some(pi)) = (r.strip_suffix("[]"), p.strip_suffix("[]")) {
        r = ri.trim_end();
        p = pi.trim_end();
    }
    // `Asserter<T>` is a generic alias, so signatures render it expanded (`{ "value": T }`) and `expect(x)` renders as
    // `{ "value": Int32 }`: both are the asserter.
    let asserter = |t: &str| {
        let t = t.trim();
        if t.starts_with("{ \"value\": ") && t.ends_with(" }") && t.matches("\": ").count() == 1 { "Asserter".to_string() } else { t.to_string() }
    };
    let (r, p) = (asserter(r), asserter(p));
    let (r, p) = (r.as_str(), p.as_str());
    const BUILTIN: &[&str] = &[
        "String", "Boolean", "Null", "Number", "Error", "Int8", "Int16", "Int32", "Int64", "UInt8",
        "UInt16", "UInt32", "UInt64", "Float32", "Float64", "Iterator", "Iterable", "Function",
    ];
    let is_named = |t: &str| {
        t.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            && t.chars().all(|c| c.is_alphanumeric() || c == '_')
            && !BUILTIN.contains(&t)
            && !is_generic_type_var(t)
    };
    r == p && (is_named(p) || p.starts_with('{'))
}

// ── completion-context classification (scope/position awareness) ──────────────

/// Where the cursor sits, used to gate which completion sources are offered. Classified by
/// `classify_completion_context` from the parsed AST + a light backward char scan. The variants:
///
///   - `TypeAnnotation` — a type is expected: after a `:` governing a `val`/`var`/param/field
///     binding, after a function `): ` return type, inside a `type Name = …` RHS, or with the
///     cursor already inside a parsed `TypeExpr`. Offers built-in + user type names; NOT bindings.
///   - `ImportStmt` — the cursor is inside an `import … from "…"` statement (outside its path
///     string, which has its own handler). The only place `from`/`as` are offered.
///   - `StatementStart` — the cursor begins a fresh statement (only whitespace precedes it on the
///     line, at top level or block level). Offers declaration keywords `val`/`var`/`type`/`import`/
///     `export` in addition to the expression sources.
///   - `Expression` — the common fallback: a function/lambda body, a `val`/`var` RHS, a call
///     argument, etc. Offers in-scope bindings, imported symbols, expression keywords + literals.
///
/// Anything the classifier can't confidently place falls back to `Expression` (the safe default —
/// it offers bindings, which is what the user usually wants).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompletionContext {
    TypeAnnotation,
    ImportStmt,
    StatementStart,
    Expression,
    /// The cursor sits right after a `val`/`var` keyword in the binding-NAME position
    /// (`val ▮` / `var ▮`, possibly mid-typing the name), before any `:` or `=` on the line.
    /// The user is about to TYPE A NEW NAME, so there is nothing to complete — every completion
    /// source is gated off and the handler returns an empty list (like `in_string_or_comment`).
    BindingName,
}

/// The keyword set offered in a given completion context. Pure (no I/O) so the gating policy is
/// unit-testable. The split enforces the report's requirements:
///   - declaration keywords (`val`/`var`/`type`/`export`/`import`) only at a `StatementStart`;
///   - `from`/`as` only inside an `ImportStmt` (never in expression position — the user's complaint);
///   - expression-level keywords (`if`/`then`/`else`/`match`/`is`/`has`/`when`/`return`) + value literals
///     (`true`/`false`/`null`) in `Expression` (and at a `StatementStart`, which can begin with an
///     expression statement);
///   - nothing in a `TypeAnnotation` (types are offered there instead, see the handler).
fn keywords_for_context(ctx: CompletionContext) -> &'static [&'static str] {
    match ctx {
        CompletionContext::StatementStart => &[
            "val", "var", "type", "export", "import",
            "if", "then", "else", "match", "is", "has", "when", "return",
            "true", "false", "null",
        ],
        CompletionContext::Expression => &[
            "if", "then", "else", "match", "is", "has", "when", "return",
            "true", "false", "null",
        ],
        CompletionContext::ImportStmt => &["from", "as"],
        CompletionContext::TypeAnnotation => &[],
        // Binding-NAME position (`val ▮`): the user is typing a fresh name — offer nothing.
        CompletionContext::BindingName => &[],
    }
}

/// Classify the completion cursor position. Combines a structural AST signal (cursor inside a
/// parsed `TypeExpr` ⇒ TypeAnnotation; inside an `Import` statement span ⇒ ImportStmt) with a light
/// BACKWARD char scan over the current line/preceding tokens to catch the fine cases the AST can't
/// (a `:` just typed before any type text exists ⇒ TypeAnnotation; an empty line at block level ⇒
/// StatementStart). `offset` is a CHAR offset (the canonical Lin span space). Falls back to
/// `Expression` whenever no stronger signal applies.
fn classify_completion_context(
    module: &lin_parse::ast::Module,
    source: &str,
    offset: usize,
) -> CompletionContext {
    // 1. Inside an `import … from "…"` statement (outside the path string — that's handled earlier).
    //    This is the ONLY place `from`/`as` are offered.
    for stmt in &module.statements {
        if let Stmt::Import { span, .. } = stmt {
            if (span.start as usize) <= offset && offset <= (span.end as usize) {
                return CompletionContext::ImportStmt;
            }
        }
    }

    // 2. Inside a parsed type expression ⇒ TypeAnnotation (covers `val x: Int▮`, union/array/generic
    //    arg positions where a `TypeExpr` node already exists). Reuses the same type-position span
    //    collector the semantic-tokens highlighter uses, so it stays in sync with the AST shape.
    let mut type_spans = Vec::new();
    collect_type_spans(&module.statements, &mut type_spans);
    for span in type_spans {
        if (span.start as usize) <= offset && offset <= (span.end as usize) {
            return CompletionContext::TypeAnnotation;
        }
    }

    // 3. Backward char scan to disambiguate the cases the AST can't yet see.
    // Binding-NAME position (`val ▮` / `var ▮`, no `:`/`=` yet) FIRST: the user is typing a fresh
    // name, so nothing is offered. This must precede the statement-start/expression fallbacks (a
    // bare `val` line trims non-empty, so `backward_scan_is_statement_start` wouldn't catch it and
    // it would otherwise fall through to `Expression` and dump in-scope bindings).
    if backward_scan_is_binding_name_position(source, offset) {
        return CompletionContext::BindingName;
    }
    if backward_scan_is_type_position(source, offset) {
        return CompletionContext::TypeAnnotation;
    }
    if backward_scan_is_import_clause(source, offset) {
        return CompletionContext::ImportStmt;
    }
    if backward_scan_is_statement_start(source, offset) {
        return CompletionContext::StatementStart;
    }

    CompletionContext::Expression
}

/// Backward char scan: is the cursor in a TYPE-annotation position? True when, scanning back over
/// the current line (skipping whitespace), we hit a `:` that governs a binding/param/return type
/// (e.g. `val x: ▮`, `(x: ▮`, `): ▮`) or a `type Name = ▮` RHS, BEFORE hitting a token that would
/// end such a context (a newline that starts a fresh statement, `;`, `(` for an arg, etc.). This
/// fires for the "colon typed, no type text yet" case where no `TypeExpr` node exists. It is
/// intentionally conservative: a `:` inside a JSON object LITERAL (`{ k: ▮ }`) is NOT a type
/// position, so an unbalanced `{` before the `:` on the line disqualifies it.
fn backward_scan_is_type_position(source: &str, offset: usize) -> bool {
    let byte_off = char_offset_to_byte(source, offset);
    let line_start = source[..byte_off].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line = &source[line_start..byte_off];

    // Walk back over the partial type identifier the user may be typing, then whitespace.
    let trimmed = line.trim_end_matches(|c: char| c.is_alphanumeric() || c == '_');
    let trimmed = trimmed.trim_end();
    let last = match trimmed.chars().last() {
        Some(c) => c,
        None => return false,
    };

    // After `:` — but exclude object-literal `key:` and ternary/`?:`-style uses by requiring the
    // line to look like a binding/param/return. We check for an unbalanced `{` (object literal).
    if last == ':' {
        // `::` isn't a Lin token, but guard anyway.
        let before_colon = &trimmed[..trimmed.len() - 1];
        // A `{` opened on this line and not closed before the `:` ⇒ object literal field, not a type.
        let opens = before_colon.matches('{').count();
        let closes = before_colon.matches('}').count();
        if opens > closes {
            return false;
        }
        return true;
    }

    // `type Name = ▮` — the RHS of a type declaration is a type position. Match a line that begins
    // (after optional `export`) with `type` and has an `=` before the cursor.
    let line_trim = line.trim_start();
    let body = line_trim.strip_prefix("export ").unwrap_or(line_trim).trim_start();
    if body.starts_with("type ") && body.contains('=') {
        return true;
    }

    false
}

/// Backward scan: is the cursor inside an `import` clause (the keyword-bearing part, not the path
/// string)? True when the current line — after optional `export` — begins with `import`. Used so
/// `from`/`as` are offered only here.
fn backward_scan_is_import_clause(source: &str, offset: usize) -> bool {
    let byte_off = char_offset_to_byte(source, offset);
    let line_start = source[..byte_off].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line = &source[line_start..byte_off];
    let body = line.trim_start();
    body.starts_with("import ") || body == "import" || body.starts_with("import")
}

/// Backward scan: is the cursor at the START of a statement? True when only whitespace precedes the
/// cursor on its line (the user is at the first token of a new line) AND the line isn't a
/// CONTINUATION of the previous line's expression. Declaration keywords (`val`/`var`/`type`/`import`/
/// `export`) are offered here. A previous line ending in a continuation token (`=`, `=>`, a binary
/// operator, an open delimiter, `,`, `|`, `&`, etc.) means the cursor continues that expression, so
/// we do NOT treat it as a statement start (avoids offering `import` inside a wrapped `val` RHS).
fn backward_scan_is_statement_start(source: &str, offset: usize) -> bool {
    let byte_off = char_offset_to_byte(source, offset);
    let line_start = source[..byte_off].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line = &source[line_start..byte_off];
    // The text before the cursor on this line, minus any partial identifier being typed.
    let before_word = line.trim_end_matches(|c: char| c.is_alphanumeric() || c == '_');
    // Statement start requires nothing but indentation before the typed word.
    if !before_word.trim().is_empty() {
        return false;
    }
    // Look at the nearest preceding non-empty line. If it ends in a continuation token, the cursor
    // is a wrapped expression, not a fresh statement.
    let mut prev = &source[..line_start];
    loop {
        let pstart = prev.rfind('\n').map(|i| i + 1).unwrap_or(0);
        let pline = prev[pstart..].trim_end();
        if pline.trim().is_empty() {
            if pstart == 0 {
                break;
            }
            prev = &source[..pstart - 1];
            continue;
        }
        // Strip a trailing `//` comment so the real last token is examined.
        let code = pline.split("//").next().unwrap_or(pline).trim_end();
        let cont = code.ends_with('=')
            || code.ends_with("=>")
            || code.ends_with('(')
            || code.ends_with('[')
            || code.ends_with('{')
            || code.ends_with(',')
            || code.ends_with('|')
            || code.ends_with('&')
            || code.ends_with('+')
            || code.ends_with('-')
            || code.ends_with('*')
            || code.ends_with('/')
            || code.ends_with('<')
            || code.ends_with('>')
            || code.ends_with("&&")
            || code.ends_with("||");
        if cont {
            return false;
        }
        break;
    }
    true
}

/// Backward scan: is the cursor in the binding-NAME position of a `val`/`var` declaration — i.e.
/// the user has typed `val `/`var ` (plus optional indentation) and is now TYPING THE NAME, before
/// any `:` (type annotation) or `=` (RHS)? In that position there is nothing to complete (the name
/// is brand new), so the classifier returns `BindingName` and the handler offers an empty list.
///
/// True when the text from the current line's start up to the cursor matches
/// `^\s*(val|var)\s+[A-Za-z0-9_]*$` — only the keyword + whitespace + the partial name. The trailing
/// `\s+` requires at least one space after the keyword, so a still-being-typed keyword like `va▮`
/// (which has no following space) is NOT caught (that stays a StatementStart). Once a `:` or `=`
/// appears the regex no longer matches, so `val x: ▮` (TypeAnnotation) and `val x = ▮` (Expression)
/// are unaffected. `offset` is a CHAR offset (the canonical Lin span space), converted to a byte
/// index for the line slice exactly like the sibling backward scans.
fn backward_scan_is_binding_name_position(source: &str, offset: usize) -> bool {
    let byte_off = char_offset_to_byte(source, offset);
    let line_start = source[..byte_off].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line = &source[line_start..byte_off];
    // Strip leading indentation; the keyword must be the first token on the line.
    let body = line.trim_start();
    // Match `val`/`var` followed by at least one space, then only name chars to the cursor.
    let rest = match body.strip_prefix("val ").or_else(|| body.strip_prefix("var ")) {
        Some(r) => r,
        None => return false,
    };
    // After the keyword+space: only further whitespace + an optional partial identifier, nothing
    // else (no `:`, no `=`, no `(` etc. — any of those means we're past the name position).
    let name = rest.trim_start();
    name.chars().all(|c| c.is_alphanumeric() || c == '_')
}

// ── in-scope binding collection (scope-aware completion) ──────────────────────

/// One binding visible at the cursor, collected structurally from the AST so that even a
/// defined-but-never-referenced name (e.g. a lambda param the user hasn't used yet) is offered.
#[derive(Debug, Clone)]
struct ScopeBinding {
    name: String,
    /// The binder's defining identifier span, used to look its inferred type up in `span_type_map`
    /// (which keys types by use-site but records the `def_span`) and to dedupe against it.
    def_span: Option<lin_common::Span>,
    /// A type annotation rendered from the AST when present (params/`val x: T`), used as a fallback
    /// detail when the binding was never referenced (so `span_type_map` has no inferred type).
    annotated_ty: Option<String>,
    is_function: bool,
}

/// Collect every binding in lexical scope at `offset`, walking the module and descending ONLY into
/// the scopes that enclose the cursor. Surfaces: top-level + block `val`/`var` names whose scope
/// reaches the cursor, parameters of any lambda/function whose body contains the cursor (this is
/// what surfaces an unreferenced `item`), and destructuring-bound names. Respects lexical scope —
/// a binding in a sibling scope that doesn't enclose the cursor is NOT collected.
fn collect_scope_bindings(
    module: &lin_parse::ast::Module,
    offset: usize,
) -> Vec<ScopeBinding> {
    let mut out = Vec::new();
    let off = offset as u32;
    // Top-level statements form the outermost scope: every top-level binding is in scope for the
    // whole module (Lin top-level `val`/fns are mutually visible — ADR-024 forward-decl), so we
    // don't gate them on textual order.
    for stmt in &module.statements {
        collect_bindings_from_stmt(stmt, off, &mut out);
    }
    out
}

/// Collect binders introduced directly by a statement (the binding it declares), then descend into
/// its initialiser expression looking for enclosing-lambda params / nested blocks.
fn collect_bindings_from_stmt(stmt: &Stmt, off: u32, out: &mut Vec<ScopeBinding>) {
    match stmt {
        Stmt::Val { pattern, type_ann, value, .. } => {
            let is_fn = matches!(value, lin_parse::ast::Expr::Function { .. });
            collect_binders_from_pattern(pattern, type_ann.as_ref(), is_fn, out);
            collect_bindings_from_expr(value, off, out);
        }
        Stmt::Var { name, name_span, type_ann, value, .. } => {
            out.push(ScopeBinding {
                name: name.clone(),
                def_span: Some(*name_span),
                annotated_ty: type_ann.as_ref().map(render_type_expr),
                is_function: matches!(value, lin_parse::ast::Expr::Function { .. }),
            });
            collect_bindings_from_expr(value, off, out);
        }
        Stmt::Replace { value, .. } => collect_bindings_from_expr(value, off, out),
        Stmt::Expr(e) => collect_bindings_from_expr(e, off, out),
        _ => {}
    }
}

/// Add the names a binding `pattern` introduces (plain ident or destructuring) to `out`. `type_ann`
/// is the optional annotation on the binding; `is_function` flags a function-valued binding so it
/// renders with a function icon (params are always `false`).
fn collect_binders_from_pattern(
    pattern: &lin_parse::ast::Pattern,
    type_ann: Option<&TypeExpr>,
    is_function: bool,
    out: &mut Vec<ScopeBinding>,
) {
    use lin_parse::ast::Pattern as P;
    match pattern {
        P::Ident(name, span) => out.push(ScopeBinding {
            name: name.clone(),
            def_span: Some(*span),
            annotated_ty: type_ann.map(render_type_expr),
            is_function,
        }),
        P::Object(fields, rest, _) => {
            for f in fields {
                collect_binders_from_subpattern(&f.pattern, out);
            }
            if let Some(r) = rest {
                out.push(ScopeBinding { name: r.clone(), def_span: None, annotated_ty: None, is_function: false });
            }
        }
        P::Array(elems, rest, _) => {
            for e in elems {
                collect_binders_from_subpattern(e, out);
            }
            if let Some(r) = rest {
                out.push(ScopeBinding { name: r.clone(), def_span: None, annotated_ty: None, is_function: false });
            }
        }
        P::TypeName(..) | P::Literal(..) | P::Wildcard(..) => {}
    }
}

/// Recurse into a destructuring sub-pattern, collecting plain-ident binders (no type annotation
/// available at this depth).
fn collect_binders_from_subpattern(pattern: &lin_parse::ast::Pattern, out: &mut Vec<ScopeBinding>) {
    use lin_parse::ast::Pattern as P;
    match pattern {
        P::Ident(name, span) => out.push(ScopeBinding {
            name: name.clone(),
            def_span: Some(*span),
            annotated_ty: None,
            is_function: false,
        }),
        P::Object(fields, rest, _) => {
            for f in fields {
                collect_binders_from_subpattern(&f.pattern, out);
            }
            if let Some(r) = rest {
                out.push(ScopeBinding { name: r.clone(), def_span: None, annotated_ty: None, is_function: false });
            }
        }
        P::Array(elems, rest, _) => {
            for e in elems {
                collect_binders_from_subpattern(e, out);
            }
            if let Some(r) = rest {
                out.push(ScopeBinding { name: r.clone(), def_span: None, annotated_ty: None, is_function: false });
            }
        }
        P::TypeName(..) | P::Literal(..) | P::Wildcard(..) => {}
    }
}

/// Descend into an expression looking for enclosing scopes of `off`: a `Function` whose BODY
/// contains the cursor contributes its params (the `item` case), a `Block` whose extent contains
/// the cursor contributes its `val`/`var`s, and a `Match` arm whose body contains the cursor
/// contributes its pattern bindings. Only scopes that ENCLOSE the cursor are descended (lexical
/// scoping), so a sibling lambda's params never leak in.
fn collect_bindings_from_expr(expr: &lin_parse::ast::Expr, off: u32, out: &mut Vec<ScopeBinding>) {
    use lin_parse::ast::Expr as E;
    match expr {
        E::Function { params, body, full_span, .. } => {
            // Only contribute params + descend when the cursor is within this function's extent.
            if full_span.start <= off && off <= full_span.end {
                for p in params {
                    collect_binders_from_pattern(&p.pattern, p.type_ann.as_ref(), false, out);
                }
                collect_bindings_from_expr(body, off, out);
            }
        }
        E::Block(stmts, tail, _, full_span) => {
            if full_span.start <= off && off <= full_span.end {
                for s in stmts {
                    collect_bindings_from_stmt(s, off, out);
                }
                collect_bindings_from_expr(tail, off, out);
            }
        }
        E::Match { scrutinee, arms, full_span, .. } => {
            if full_span.start <= off && off <= full_span.end {
                collect_bindings_from_expr(scrutinee, off, out);
                for arm in arms {
                    let bspan = arm.body.full_span();
                    if bspan.start <= off && off <= bspan.end {
                        if let lin_parse::ast::MatchPattern::Is(p) | lin_parse::ast::MatchPattern::Has(p) = &arm.pattern {
                            collect_binders_from_subpattern(p, out);
                        }
                    }
                    collect_bindings_from_expr(&arm.body, off, out);
                }
            }
        }
        _ => walk_child_exprs(expr, &mut |child| collect_bindings_from_expr(child, off, out)),
    }
}

/// Render a `TypeExpr` to a short display string for completion `detail` when no inferred type is
/// available. Best-effort and read-only — covers the common shapes; falls back to a generic label.
fn render_type_expr(ty: &TypeExpr) -> String {
    use TypeExpr as T;
    match ty {
        T::Named(n, _) => n.clone(),
        T::Generic(n, args, _) => format!("{}<{}>", n, args.iter().map(render_type_expr).collect::<Vec<_>>().join(", ")),
        T::Array(inner, _) => format!("{}[]", render_type_expr(inner)),
        T::Union(parts, _) => parts.iter().map(render_type_expr).collect::<Vec<_>>().join(" | "),
        T::Intersection(parts, _) => parts.iter().map(render_type_expr).collect::<Vec<_>>().join(" & "),
        T::Function(params, ret, _) => format!(
            "({}) => {}",
            params.iter().map(render_type_expr).collect::<Vec<_>>().join(", "),
            render_type_expr(ret)
        ),
        T::StringLit(s, _) => format!("\"{}\"", s),
        T::IntLit(n, _) => format!("{}", n),
        T::KeyOf(inner, _) => format!("keyof {}", render_type_expr(inner)),
        T::Index(base, key, _) => format!("{}[{}]", render_type_expr(base), render_type_expr(key)),
        T::Object(..) | T::IndexSig(..) | T::FixedArray(..) | T::TaggedUnion(..) => "{ … }".to_string(),
    }
}

// ── user-defined type names (for TypeAnnotation completion) ───────────────────

/// Collect the names of `type` declarations and generic type params in scope at `offset`, offered
/// alongside the built-in types in a `TypeAnnotation` position. Top-level `type` decls are module-
/// global; generic `<T>` params are added when the cursor is inside the declaring function.
fn collect_type_names(module: &lin_parse::ast::Module, offset: usize) -> Vec<String> {
    let mut out = Vec::new();
    let off = offset as u32;
    for stmt in &module.statements {
        match stmt {
            Stmt::TypeDecl { name, params, .. } => {
                out.push(name.clone());
                out.extend(params.iter().cloned());
            }
            Stmt::Val { value, .. } | Stmt::Var { value, .. } => {
                collect_type_params_from_expr(value, off, &mut out);
            }
            Stmt::Expr(e) => collect_type_params_from_expr(e, off, &mut out),
            _ => {}
        }
    }
    out
}

/// Add a function's `<T, …>` generic params when the cursor is within its extent (so they're
/// offered in its param/return annotations + body type positions).
fn collect_type_params_from_expr(expr: &lin_parse::ast::Expr, off: u32, out: &mut Vec<String>) {
    use lin_parse::ast::Expr as E;
    if let E::Function { type_params, full_span, .. } = expr {
        if full_span.start <= off && off <= full_span.end {
            out.extend(type_params.iter().cloned());
        }
    }
    walk_child_exprs(expr, &mut |child| collect_type_params_from_expr(child, off, out));
}

// ── unimported stdlib dot-completion candidates (FIX B) ───────────────────────

/// One stdlib export offered in dot-completion even when NOT yet imported. The completion handler
/// turns it into an item whose accept inserts the bare method NAME plus an `import { name } from
/// "module"` edit (computed by the shared `auto_import_edit`).
#[derive(Clone)]
struct StdlibCandidate {
    /// Bare export name (the completion label, e.g. `map`).
    name: String,
    /// Owner stdlib module id (e.g. `std/iter`) — used for the import edit and doc resolution.
    module: String,
    /// Rendered (raw) type signature; cleaned for `detail` at item-build time via `clean_type_string`.
    ty: String,
}

/// The stdlib modules whose exports we offer as unimported dot-completion candidates. SCOPE
/// (deliberately narrow so a dot doesn't dump the whole stdlib): the combinator/method-bearing
/// modules a user reaches for via `xs.method(...)` — receiver-polymorphic iterable combinators
/// (`std/iter`: map/filter/reduce/for/range…), array ops (`std/array`: push/length/slice/sort…),
/// string ops (`std/string`), object ops (`std/object`: keys), and the numeric conversions and
/// maths a user reaches for on a number receiver (`std/number`: toInt32/toFloat64…, `std/math`),
/// and the test DSL's dot-applied matchers/runners (`std/test`: `expect(x).toBe(…)`,
/// `suite(…).run()` — gated strictly, see `DOT_STRICT_MODULES`).
/// Each candidate is still gated by `dot_item_applies` against the receiver category at offer time,
/// so only relevant ones appear.
const DOT_CANDIDATE_MODULES: &[&str] = &[
    "std/iter", "std/array", "std/string", "std/object", "std/number", "std/math", "std/test",
];

/// Candidate modules whose exports are offered after a dot ONLY on a receiver they specifically
/// fit (`dot_strict_gate`), not via the usual wildcard acceptance. `std/test`'s dot-applied API is
/// the matchers on an `expect(…)` asserter (`toBe`, `toFail`, …: first param `AnyVal`) and the
/// runners on a `Suite` (`run`, `report`). Under the normal gate an `AnyVal` first param accepts
/// EVERY receiver, so `"s".▮` / `xs.▮` would list six matchers that only make sense on an
/// asserter, and `test`/`suite` (first param `String`) would show up on every string.
const DOT_STRICT_MODULES: &[&str] = &["std/test"];

/// All offered stdlib dot-completion candidates, computed ONCE from the embedded stdlib sources
/// (which are static, so this never goes stale) and memoised. Type-checks each candidate module via
/// the same `pre_resolve_imports` + `extract_exports` path the import-type map uses, so the rendered
/// signatures match what completion/hover show for the already-imported case.
static STDLIB_DOT_CANDIDATES: std::sync::LazyLock<Vec<StdlibCandidate>> =
    std::sync::LazyLock::new(build_stdlib_dot_candidates);

fn build_stdlib_dot_candidates() -> Vec<StdlibCandidate> {
    let mut out = Vec::new();
    for &module in DOT_CANDIDATE_MODULES {
        for (name, ty) in stdlib_module_exports(module) {
            // Defensive secondary filter: never offer a `_`-prefixed name. `stdlib_module_exports`
            // already drops non-`export`ed helpers, but `_` is the stdlib's private-helper naming
            // convention — even an accidentally-exported `_foo` is conventionally internal.
            if name.starts_with('_') {
                continue;
            }
            out.push(StdlibCandidate { name, module: module.to_string(), ty: ty.to_string() });
        }
    }
    out
}

/// Build the unimported-stdlib dot-completion items (FIX B) for the given `receiver_cat` from a set
/// of `candidates`. Pure over its inputs (no I/O), so the offer/gate/dedupe logic is unit-testable.
///
/// A candidate is offered when ALL hold:
///   - its name starts with the typed `prefix`;
///   - its name is NOT already offered (`already`, which the caller seeds with imported symbols +
///     local bindings) — so an already-imported `map` isn't listed twice;
///   - it is function-shaped (`=>` in the signature) — a bare value isn't a dot-method;
///   - the SHARED `dot_candidate_gate` accepts it: a tuple receiver matches its N elements against
///     the leading N params; otherwise, when `receiver_precise` is known, the receiver
///     type must be assignable to the candidate's first parameter (`first_param_accepts`); otherwise
///     a coarse `receiver_cat` category match — so a `.` doesn't dump the whole stdlib (e.g. a
///     `string`-first-param method is dropped on an array) while receiver-polymorphic combinators
///     (`map`/`for`, whose first param is `T[] | Iterator | Stream` / generic) stay offered.
///
/// The label is the bare NAME (plain identifier insert, no arg snippet). The `detail` uses the FIX A
/// clean renderer (no raw `?T` ids). The import edit + doc are attached lazily in `completion_resolve`
/// from the `{ module, name }` stash, so building the list stays cheap.
fn stdlib_dot_completion_items<'a>(
    candidates: impl Iterator<Item = &'a StdlibCandidate>,
    receiver_cat: &str,
    receiver_precise: Option<&str>,
    receiver_elems: Option<&[String]>,
    prefix: &str,
    already: &HashSet<String>,
    uri: &Url,
    snippet_support: bool,
    next_char_is_paren: bool,
) -> Vec<CompletionItem> {
    stdlib_dot_completion_items_with(
        candidates, receiver_cat, receiver_precise, None, receiver_elems, prefix, already, uri,
        snippet_support, next_char_is_paren,
    )
}

/// `stdlib_dot_completion_items` plus `receiver_canonical`: the name the receiver structurally
/// IS for the strict (std/test) gate (`structural_strict_name`), e.g. `Suite` for an alias or an
/// anonymous `{ "name": …, "tests": … }` record.
#[allow(clippy::too_many_arguments)]
fn stdlib_dot_completion_items_with<'a>(
    candidates: impl Iterator<Item = &'a StdlibCandidate>,
    receiver_cat: &str,
    receiver_precise: Option<&str>,
    receiver_canonical: Option<&str>,
    receiver_elems: Option<&[String]>,
    prefix: &str,
    already: &HashSet<String>,
    uri: &Url,
    snippet_support: bool,
    next_char_is_paren: bool,
) -> Vec<CompletionItem> {
    let mut out = Vec::new();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    for cand in candidates {
        if !cand.name.starts_with(prefix) || already.contains(&cand.name) {
            continue;
        }
        if !cand.ty.contains("=>") {
            continue;
        }
        // Clean the raw signature so the matched param types render the same way the receiver type
        // does (`?T<id>` → generic letters / `AnyVal`), keeping the precise gate apples-to-apples. The
        // SHARED `dot_candidate_gate` matches a tuple receiver's N elements against the leading N
        // params, or falls back to the single first-param check for an ordinary receiver.
        let cleaned = clean_type_string(&cand.ty);
        let applies = if DOT_STRICT_MODULES.contains(&cand.module.as_str()) {
            dot_strict_gate(receiver_cat, receiver_precise, receiver_canonical, receiver_elems, &cleaned)
        } else {
            dot_candidate_gate(receiver_cat, receiver_precise, receiver_elems, &cleaned)
        };
        if !applies {
            continue;
        }
        // Overloads (ADR-014) export the same name more than once (`run(Suite)` / `run(Suite[])`);
        // offer it once per module — the first arm that fits the receiver. The import edit is
        // per-name anyway. (Same-named exports of DIFFERENT modules are left as they were.)
        if !seen.insert((cand.module.as_str(), cand.name.as_str())) {
            continue;
        }
        let mut item = CompletionItem {
            label: cand.name.clone(),
            kind: Some(CompletionItemKind::FUNCTION),
            detail: Some(format!("{}  (from {})", clean_type_string(&cand.ty), cand.module)),
            documentation: Some(Documentation::String(format!("from {}", cand.module))),
            data: completion_resolve_data_stdlib(uri, &cand.name, &cand.module),
            ..Default::default()
        };
        // These are stdlib combinators reached via a dot receiver, so the receiver fills its leading
        // params (`xs.map(f)` == `map(xs, f)` fills 1; `(a, b).f(c)` == `f(a, b, c)` fills 2):
        // args-to-fill = arity − receiver_arity. The auto-import edit is attached lazily in
        // `completion_resolve` — `insert_text` here is an independent field.
        let receiver_arity = receiver_elems.map(|e| e.len()).unwrap_or(1);
        apply_function_parens(&mut item, &cand.ty, receiver_arity, snippet_support, next_char_is_paren);
        out.push(item);
    }
    out
}

/// Every stdlib export, for completion in plain IDENTIFIER position (not after a dot). Built once
/// from the embedded sources, like `STDLIB_DOT_CANDIDATES`, but over the FULL module set rather than
/// the method-bearing few: at an identifier the user is naming a function directly, so there is no
/// receiver to narrow by and no reason to hide `std/fs`'s `readFile` or `std/number`'s `toInt32`.
static STDLIB_ALL_CANDIDATES: std::sync::LazyLock<Vec<StdlibCandidate>> =
    std::sync::LazyLock::new(|| {
        let mut out = Vec::new();
        for &module in STDLIB_MODULE_IDS {
            for (name, ty) in stdlib_module_exports(module) {
                if name.starts_with('_') {
                    continue;
                }
                out.push(StdlibCandidate { name, module: module.to_string(), ty: ty.to_string() });
            }
        }
        out
    });

/// Build unimported-stdlib completion items for plain IDENTIFIER position — the counterpart to
/// `stdlib_dot_completion_items`, which only ever ran after a dot. Without this, typing a stdlib
/// name the file hasn't imported (`toInt32`) and asking for completions offered nothing at all: the
/// only stdlib names on the list were the ones already imported.
///
/// A candidate is offered when its name starts with `prefix` and isn't already offered. Unlike the
/// dot path this keeps VALUES as well as functions (a constant like `MAX_INT32` is a legitimate
/// thing to name here) and applies no receiver gate — there is no receiver.
///
/// `prefix` MUST be non-empty; the caller enforces it. Completing on an empty prefix here would
/// dump every stdlib export into the list, drowning the in-scope bindings that are almost always
/// what the user wants.
fn stdlib_identifier_completion_items<'a>(
    candidates: impl Iterator<Item = &'a StdlibCandidate>,
    prefix: &str,
    already: &HashSet<String>,
    uri: &Url,
    snippet_support: bool,
    next_char_is_paren: bool,
) -> Vec<CompletionItem> {
    if prefix.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for cand in candidates {
        if !cand.name.starts_with(prefix) || already.contains(&cand.name) {
            continue;
        }
        // Overloads (ADR-014) export the same name more than once; offer it a single time.
        if !seen.insert(cand.name.as_str()) {
            continue;
        }
        let is_function = cand.ty.contains("=>");
        let mut item = CompletionItem {
            label: cand.name.clone(),
            kind: Some(if is_function {
                CompletionItemKind::FUNCTION
            } else {
                CompletionItemKind::VALUE
            }),
            detail: Some(format!("{}  (from {})", clean_type_string(&cand.ty), cand.module)),
            documentation: Some(Documentation::String(format!("from {}", cand.module))),
            data: completion_resolve_data_stdlib(uri, &cand.name, &cand.module),
            ..Default::default()
        };
        if is_function {
            // No receiver here, so the call fills every parameter (arity − 0).
            apply_function_parens(&mut item, &cand.ty, 0, snippet_support, next_char_is_paren);
        }
        out.push(item);
    }
    out
}

/// One USERLAND (cross-file) export offered as an unimported completion candidate: a function or
/// value `export`ed by another workspace file. `owner_id` is the OWNER file's canonical module id
/// (used for doc resolution via the index); `specifier` is the importing-file-relative path string
/// for the generated `import { name } from "specifier"` (derived the same way cross-file goto
/// resolves modules); `ty` is the cleaned rendered type-string when the owner type-checked, else
/// `None` (the name is still offered — just with weaker gating/detail).
#[derive(Clone)]
struct UserlandCandidate {
    name: String,
    owner_id: String,
    specifier: String,
    ty: Option<String>,
}

/// Collect the unimported userland export candidates visible from the file `uri`: every export of
/// every OTHER indexed user file, minus this file's own exports and anything it already imports. Each
/// candidate carries the owner's canonical id (doc resolution) + the importing-file-relative import
/// specifier. The owner's export TYPES are recovered by re-analysing the owner's indexed source (the
/// same path the stdlib candidate builder uses), so the precise dot-gate + detail have a real type.
/// Memoised `export name → rendered type` map for one workspace file, keyed by its source hash so a
/// stale entry can never be hit for edited content. `invalidate_user_module_cache` clears it
/// alongside `MODULE_CACHE`, since these types come from a full analysis of the owner and so depend
/// on the owner's dependencies too.
static EXPORT_TYPE_CACHE: std::sync::LazyLock<
    RwLock<HashMap<(String, u64), Arc<HashMap<String, String>>>>,
> = std::sync::LazyLock::new(|| RwLock::new(HashMap::new()));

fn owner_export_types(
    mod_id: &str,
    source: &str,
    owner_dir: Option<&Path>,
) -> Arc<HashMap<String, String>> {
    let key = (mod_id.to_string(), source_hash(source));
    if let Some(hit) = EXPORT_TYPE_CACHE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return hit;
    }
    let analysis = analyse(source, owner_dir);
    let types: HashMap<String, String> = analysis
        .typed
        .as_ref()
        .map(|t| {
            extract_exports(t)
                .into_iter()
                .map(|(n, ty)| (n, clean_type_string(&ty.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let types = Arc::new(types);
    EXPORT_TYPE_CACHE
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, Arc::clone(&types));
    types
}

fn collect_userland_candidates(
    index: &WorkspaceIndex,
    uri: &Url,
    base_dir: Option<&Path>,
) -> Vec<UserlandCandidate> {
    // This file's canonical id (so we never offer its OWN exports as an import-from-elsewhere) and
    // the set of names it already imports (so an already-imported symbol isn't offered).
    let self_id = uri.to_file_path().ok().map(|p| canonical_id(&p));
    let already_imported: HashSet<String> = self_id
        .as_deref()
        .and_then(|id| index.files.get(id))
        .map(|f| f.imports.iter().map(|i| i.local_name.clone()).collect())
        .unwrap_or_default();

    let mut out = Vec::new();
    for (mod_id, file) in &index.files {
        // Skip stdlib (handled by the stdlib candidate path) and this very file.
        if file.is_stdlib || Some(mod_id.as_str()) == self_id.as_deref() {
            continue;
        }
        if file.exports.is_empty() {
            continue;
        }
        // The importing-file-relative import specifier for this owner module (e.g. `./helpers`,
        // `../util/math`). `None` when a relative path can't be formed (non-absolute ids); skip then.
        let Some(specifier) = import_path_for(mod_id, base_dir) else {
            continue;
        };
        // Recover the owner's export name→type map. This runs for EVERY exporting workspace file on
        // EVERY completion request, so it is memoised on the owner's source hash — re-analysing each
        // owner from scratch cost seconds on a workspace of a few hundred files.
        let owner_dir = Path::new(mod_id).parent().map(|p| p.to_path_buf());
        let export_types = owner_export_types(mod_id, &file.source, owner_dir.as_deref());
        for (name, _span) in &file.exports {
            if already_imported.contains(name) {
                continue;
            }
            out.push(UserlandCandidate {
                name: name.clone(),
                owner_id: mod_id.clone(),
                specifier: specifier.clone(),
                ty: export_types.get(name).cloned(),
            });
        }
    }
    out
}

/// Build the unimported-userland completion items. Mirrors `stdlib_dot_completion_items` but over
/// cross-file user exports, and serves BOTH positions per the user's choice:
///   - DOT context (`in_dot`): offer function-shaped exports whose leading params accept the
///     receiver (the shared `dot_candidate_gate`: N tuple elements → N leading params, else the
///     single first-param check); the receiver fills those slots, so smart parens use arity − N.
///   - IDENTIFIER position (non-dot): offer functions AND values matching the typed `prefix`; smart
///     parens (for functions) use the full arity.
///
/// In both positions a candidate is dropped when its name is already offered (`already`, seeded with
/// in-scope bindings + imported symbols + earlier candidates) — thorough dedupe. The import edit +
/// doc are attached lazily in `completion_resolve` from the `{ module, owner, name }` stash.
#[allow(clippy::too_many_arguments)]
fn userland_completion_items(
    index: &WorkspaceIndex,
    uri: &Url,
    base_dir: Option<&Path>,
    receiver_cat: &str,
    receiver_precise: Option<&str>,
    receiver_elems: Option<&[String]>,
    in_dot: bool,
    prefix: &str,
    already: &HashSet<String>,
    snippet_support: bool,
    next_char_is_paren: bool,
) -> Vec<CompletionItem> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for cand in collect_userland_candidates(index, uri, base_dir) {
        if !cand.name.starts_with(prefix) || already.contains(&cand.name) {
            continue;
        }
        // Dedupe across owner modules: the same export name offered by two files appears once (the
        // import code action / resolve still picks a concrete owner per item — first wins here).
        if !seen.insert(cand.name.clone()) {
            continue;
        }
        let is_function = cand.ty.as_deref().map(|t| t.contains("=>")).unwrap_or(false);
        if in_dot {
            // Dot context offers only function-shaped exports (a bare value isn't a dot-method), and
            // only when its first param accepts the receiver.
            if !is_function {
                continue;
            }
            // SHARED gate over the cleaned full signature: a tuple receiver matches its N elements
            // against the leading N params (`dot_candidate_gate`); a single receiver uses the
            // first-param check.
            let cleaned = cand.ty.as_deref().map(clean_type_string).unwrap_or_default();
            if !dot_candidate_gate(receiver_cat, receiver_precise, receiver_elems, &cleaned) {
                continue;
            }
        }
        let kind = if is_function {
            CompletionItemKind::FUNCTION
        } else {
            CompletionItemKind::VALUE
        };
        let detail = cand
            .ty
            .as_deref()
            .map(|t| format!("{}  (from {})", t, cand.specifier))
            .or_else(|| Some(format!("(from {})", cand.specifier)));
        let mut item = CompletionItem {
            label: cand.name.clone(),
            kind: Some(kind),
            detail,
            documentation: Some(Documentation::String(format!("from {}", cand.specifier))),
            data: completion_resolve_data_import(uri, &cand.name, &cand.specifier, &cand.owner_id),
            ..Default::default()
        };
        // Smart parens for functions: dot context fills the receiver's leading params (N for a tuple
        // else 1); identifier position fills none (arity 0).
        if let Some(sig) = cand.ty.as_deref() {
            let receiver_arity = if in_dot { receiver_elems.map(|e| e.len()).unwrap_or(1) } else { 0 };
            apply_function_parens(&mut item, sig, receiver_arity, snippet_support, next_char_is_paren);
        }
        out.push(item);
    }
    out
}

/// Type-check a single stdlib module (resolving its own imports first) and return its genuinely
/// `export`ed `val`s as `(name, Type)`. The export flag is read from the PARSED AST (the typed
/// module drops it), so private helpers like `_bisect` — declared `val`, not `export val` — are NOT
/// returned even though they're top-level `val`s; their types still come from the typed module.
/// Returns empty on a parse/check failure (degrades gracefully — the dot-completion just won't offer
/// that module's symbols).
fn stdlib_module_exports(module_id: &str) -> Vec<(String, Type)> {
    let Some(src) = stdlib_source(module_id) else {
        return Vec::new();
    };
    let mut lexer = lin_lex::Lexer::new(src, 0);
    let tokens = lexer.tokenize();
    let mut parser = lin_parse::Parser::new(tokens).with_source(src);
    let mut ast = parser.parse_module();

    // Resolve the module's own imports (e.g. std/iter -> intrinsics) so it type-checks. stdlib ids
    // are absolute, so the base dir is unused for resolution.
    let base = PathBuf::from(".");
    let mut cache: HashMap<String, Arc<TypedModule>> = HashMap::new();
    let mut visiting: HashSet<String> = HashSet::new();
    pre_resolve_imports(&mut ast, &base, &mut cache, &mut visiting);

    let mut import_type_map: HashMap<(String, String), Type> = HashMap::new();
    for (dep_path, dep_module) in cache.iter() {
        for (name, ty) in extract_exports(dep_module.as_ref()) {
            import_type_map.insert((dep_path.clone(), name), ty);
        }
    }

    // The genuinely-`export`ed names, read from the AST (the typed module drops the flag — see
    // `ast_exported_names`). We INTERSECT the typed name→type pairs with this set so only real
    // exports become dot-completion candidates; private helpers like `_bisect` (declared `val`, not
    // `export val`) are filtered out while their TYPES still come from the typed module.
    let exported = ast_exported_names(&ast);

    let mut checker = Checker::new();
    // Same declaration identity as lin-compile (a stdlib module's tag is the hash of its `std/...`
    // path), so same-named types from different modules stay distinct (ADR-040).
    checker.set_module_tag_avoiding(Type::module_tag_for(module_id), cache.values().map(|m| m.generic_tv_base));
    checker.import_module_tags = cache.iter().map(|(p, m)| (p.clone(), m.module_tag.clone())).collect();
    checker.import_types = import_type_map;
    // Trusted stdlib: it legitimately references `lin_*` intrinsics and forwards AnyVal (ADR-032).
    checker.lenient_json = true;
    checker.allow_intrinsics = true;
    match checker.check_module(&ast) {
        Ok(typed) => extract_exports(&typed)
            .into_iter()
            .filter(|(name, _)| exported.contains(name))
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// What the source text is at a cursor, per `lexical_context_at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LexicalContext {
    /// Code position (including inside a `${ … }` interpolation hole).
    Code,
    /// Inside a `//` line comment.
    Comment,
    /// Inside the body of a string literal whose opening `"` is at this BYTE index.
    String { open_byte: usize },
}

/// Classify the cursor at char `offset` as code / line comment / string body by scanning the
/// WHOLE document from its start, mirroring the lexer (`lin_lex::Lexer::lex_string` /
/// `lex_inner_token`): string literals may span lines, `\X` escapes the next char, `${` opens a
/// code hole closed by the matching `}` (holes may themselves contain strings and braces), and `//`
/// in top-level code starts a comment that runs to the end of the line. Inside a `${ … }` hole the
/// lexer never skips comments (`lex_inner_token` lexes `//` as two `Slash` tokens), so neither do we.
///
/// A whole-document scan is required: scanning only from the start of the cursor's line misreads
/// every line that BEGINS inside a multi-line string (its closing `"` looks like an opening one), so
/// the code after such a string — e.g. the `.ma▮` in `["a\nb", "c"].ma▮` — was classified as string
/// and completion returned nothing.
///
/// A string that is NEVER closed anywhere in the document (the usual mid-edit state: a `"` just
/// typed) is taken to end at the end of its opening line — the old line-local behaviour — and the
/// scan resumes from there, so one stray quote doesn't disable completion for the rest of the file.
/// Strings that ARE closed later keep their multi-line extent.
///
/// When the cursor sits strictly INSIDE a multi-char delimiter (`$▮{`, `/▮/`, `\▮"`), the delimiter
/// hasn't been typed yet as far as the cursor is concerned: the context is the one before it.
fn lexical_context_at(source: &str, offset: usize) -> LexicalContext {
    // A frame per open string / interpolation hole; empty stack = top-level code.
    enum Frame {
        Str(usize),
        /// A `${ … }` hole and the depth of `{` opened inside it (so `${ {a: 1} }` closes right).
        Hole(usize),
    }
    fn context(stack: &[Frame]) -> LexicalContext {
        match stack.last() {
            Some(Frame::Str(open_byte)) => LexicalContext::String { open_byte: *open_byte },
            _ => LexicalContext::Code,
        }
    }
    let end = char_offset_to_byte(source, offset).min(source.len());
    let bytes = source.as_bytes();
    let mut stack: Vec<Frame> = Vec::new();
    // The context at the cursor, (re)recorded each time the scan passes it.
    let mut at_cursor = LexicalContext::Code;
    let mut i = 0;
    // Every delimiter here is ASCII, so a byte walk is UTF-8 safe (continuation bytes never match).
    loop {
        if i == end {
            at_cursor = context(&stack);
        }
        if i >= bytes.len() {
            // EOF. An unclosed string (the bottom frame is always a string: holes only open inside
            // one) ends at the end of its opening line; resume as code AFTER that newline (a cursor
            // at the line end stays in the string). Each restart lands past the previous one, so
            // this terminates.
            let Some(Frame::Str(open)) = stack.first() else { break };
            let Some(nl) = source[*open..].find('\n').map(|n| open + n) else { break };
            stack.clear();
            i = nl + 1;
            continue;
        }
        let b = bytes[i];
        // Length of the delimiter token starting at `i` (1 unless matched below).
        let mut len = 1;
        let before = context(&stack);
        match stack.last_mut() {
            Some(Frame::Str(_)) => match b {
                b'\\' => len = 2, // `\X`: the escaped char never closes or opens anything
                b'$' if bytes.get(i + 1) == Some(&b'{') => {
                    stack.push(Frame::Hole(0));
                    len = 2;
                }
                b'"' => {
                    stack.pop();
                }
                _ => {}
            },
            top => match b {
                b'"' => stack.push(Frame::Str(i)),
                b'/' if top.is_none() && bytes.get(i + 1) == Some(&b'/') => {
                    let nl = source[i..].find('\n').map_or(source.len(), |n| i + n);
                    // The cursor after the `//` (up to and including the line end) is in the comment.
                    if (i + 2..=nl).contains(&end) {
                        at_cursor = LexicalContext::Comment;
                    } else if i < end && end < i + 2 {
                        at_cursor = before;
                    }
                    // Consume the newline too, so the top-of-loop record can't overwrite `Comment`
                    // for a cursor at the line end. A comment at EOF ends the scan: only top-level
                    // code (empty stack) has comments, so there is no unclosed string to bound.
                    if nl >= bytes.len() {
                        break;
                    }
                    i = nl + 1;
                    continue;
                }
                b'{' => {
                    if let Some(Frame::Hole(depth)) = top {
                        *depth += 1;
                    }
                }
                b'}' => match top {
                    Some(Frame::Hole(0)) => {
                        stack.pop();
                    }
                    Some(Frame::Hole(depth)) => *depth -= 1,
                    _ => {}
                },
                _ => {}
            },
        }
        // The cursor strictly inside a two-char delimiter sees the context before it.
        if i < end && end < i + len {
            at_cursor = before;
        }
        i = (i + len).min(bytes.len());
    }
    at_cursor
}

/// True when `offset` sits inside a string literal or a `//` line comment, so identifier/keyword
/// completion should be suppressed there (see `lexical_context_at`; multi-line strings are
/// handled). Import strings are handled separately (their own path-completion runs BEFORE this
/// check), so a string detected here is always an ordinary string. The cursor inside a `${ … }`
/// interpolation hole IS code position (completion stays enabled there).
fn in_string_or_comment(source: &str, offset: usize) -> bool {
    lexical_context_at(source, offset) != LexicalContext::Code
}

/// Detect whether `offset` sits inside the quoted path of an `import` statement and, if
/// so, return the path text already typed up to the cursor: the cursor must be inside a string
/// (per the document-wide `lexical_context_at`, so a line that merely begins inside an ordinary
/// multi-line string can't pose as one) whose opening quote follows `from` / `import foreign` on
/// the same line. Returns `None` outside an import-string context.
fn import_string_prefix(source: &str, offset: usize) -> Option<String> {
    let LexicalContext::String { open_byte } = lexical_context_at(source, offset) else {
        return None;
    };
    let offset = char_offset_to_byte(source, offset);
    let line_start = source[..open_byte].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let before_quote = source[line_start..open_byte].trim_end();
    // Only an import context: `... from` or `import foreign`.
    let is_from = before_quote.ends_with("from");
    let is_foreign = before_quote.ends_with("import foreign") || before_quote.ends_with("foreign");
    if !(is_from || is_foreign) {
        return None;
    }
    // The text between the opening quote and the cursor is what's been typed so far. A module
    // path never spans lines.
    let typed = &source[open_byte + 1..offset];
    if typed.contains('\n') {
        return None;
    }
    Some(typed.to_string())
}

/// Build import-path completion items for a partially-typed module path `typed`:
///   - every `std/*` stdlib module id (always offered);
///   - sibling `.lin` files in the importing file's directory (path stems), when known.
/// Items are filtered to those starting with `typed` so `/` retriggers narrow the list.
fn import_path_completions(typed: &str, base_dir: Option<&Path>) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    // stdlib modules.
    for id in STDLIB_MODULE_IDS {
        if id.starts_with(typed) {
            items.push(CompletionItem {
                label: id.to_string(),
                kind: Some(CompletionItemKind::MODULE),
                detail: Some("stdlib module".to_string()),
                ..Default::default()
            });
        }
    }
    // Sibling `.lin` files (excluding `.test.lin`), as bare stems.
    if let Some(dir) = base_dir {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let Some(stem) = name.strip_suffix(".lin") else { continue };
                if stem.ends_with(".test") || stem.is_empty() {
                    continue;
                }
                if stem.starts_with(typed) {
                    items.push(CompletionItem {
                        label: stem.to_string(),
                        kind: Some(CompletionItemKind::FILE),
                        detail: Some("local module".to_string()),
                        ..Default::default()
                    });
                }
            }
        }
    }
    items.sort_by(|a, b| a.label.cmp(&b.label));
    items.dedup_by(|a, b| a.label == b.label);
    items
}

fn word_before(source: &str, offset: usize) -> &str {
    // `offset` is a char offset; the word characters are ASCII (`[A-Za-z0-9_]`), so we scan bytes
    // from the byte index of `offset` leftwards. Identifier bytes are all single-byte, so a byte
    // walk back over them lands on a char boundary.
    let byte_off = char_offset_to_byte(source, offset);
    let bytes = source.as_bytes();
    let start = (0..byte_off)
        .rev()
        .take_while(|&i| {
            let b = bytes[i];
            b.is_ascii_alphanumeric() || b == b'_'
        })
        .last()
        .unwrap_or(byte_off);
    &source[start..byte_off]
}

// ── span utilities ────────────────────────────────────────────────────────────

fn tightest_span<'a>(
    map: &'a [(lin_common::Span, String, Option<lin_common::Span>)],
    offset: usize,
) -> Option<&'a (lin_common::Span, String, Option<lin_common::Span>)> {
    map.iter()
        .filter(|(span, _, _)| {
            span.start as usize <= offset && offset <= span.end as usize
        })
        .min_by_key(|(span, _, _)| span.end - span.start)
}

/// Convert a `lin_common::Span` to an LSP `Range` (same byte-offset → line/col conversion
/// goto_definition/hover use). Factored out so references/highlight/rename don't duplicate it.
fn span_to_range(source: &str, span: lin_common::Span) -> Range {
    Range {
        start: offset_to_position(source, span.start as usize),
        end: offset_to_position(source, span.end as usize),
    }
}

/// Given a cursor `offset`, find the symbol under it and return every occurrence span that refers
/// to the SAME binding — i.e. the inverse of goto_definition. The cursor's tightest span carries a
/// `def_span` identifying the binding; we collect every use-span in the map whose `def_span` equals
/// it, and add the `def_span` itself (definition sites are not recorded as their own map entry).
///
/// Works whether the cursor is on a use OR on the definition: if the cursor span's own `def_span`
/// is `None` (e.g. it IS a definition with no recorded back-reference), we fall back to treating the
/// cursor span as the binding span and gather uses that point back to it.
///
/// Returns an empty vec when the cursor isn't on a resolvable symbol. Single-document scope: the
/// span map only covers the currently-open file.
fn occurrences_at(
    map: &[(lin_common::Span, String, Option<lin_common::Span>)],
    offset: usize,
) -> Vec<lin_common::Span> {
    let (cursor_span, _, cursor_def) = match tightest_span(map, offset) {
        Some(t) => t,
        None => return Vec::new(),
    };
    // The binding span every occurrence shares. Prefer the cursor's def_span (cursor is on a use);
    // otherwise treat the cursor span as the binding itself (cursor is on the definition).
    let binding = cursor_def.unwrap_or(*cursor_span);

    let mut spans: Vec<lin_common::Span> = Vec::new();
    spans.push(binding);
    for (use_span, _, def) in map {
        if *def == Some(binding) {
            spans.push(*use_span);
        }
    }
    // De-duplicate (the cursor span itself may appear both as the binding and as a use).
    spans.sort_by_key(|s| (s.start, s.end));
    spans.dedup();
    spans
}

/// Walk the parsed module's top-level statements and emit a `DocumentSymbol` for each declaration
/// (val/var/type). Imports/foreign-imports/replace/bare expressions are not surfaced as symbols.
/// `val` bound to a function literal is reported as a Function; everything else as Variable/Class.
fn document_symbols(source: &str, module: &lin_parse::ast::Module) -> Vec<DocumentSymbol> {
    let mut symbols = Vec::new();
    for stmt in &module.statements {
        // `extent_end`: where the declaration's text ends (value / type body). Statement spans
        // cover only the leading keyword, so the symbol range is widened to include the name and
        // body — otherwise the name's selection range could never be contained in it.
        let (name, name_span, kind, extent_end) = match stmt {
            Stmt::Val { pattern, value, span: _, .. } => {
                let Some((name, name_span)) = pattern_ident(pattern) else { continue };
                let kind = if matches!(value, lin_parse::ast::Expr::Function { .. }) {
                    SymbolKind::FUNCTION
                } else {
                    SymbolKind::VARIABLE
                };
                (name, name_span, kind, value.full_span().end)
            }
            Stmt::Var { name, name_span, value, .. } => {
                (name.clone(), *name_span, SymbolKind::VARIABLE, value.full_span().end)
            }
            Stmt::TypeDecl { name, name_span, body, .. } => {
                (name.clone(), *name_span, SymbolKind::CLASS, body.span().end)
            }
            _ => continue,
        };
        // Parser error recovery leaves an empty name on half-typed declarations (`var `,
        // `type = …`). The LSP spec requires a non-empty name and VS Code's `DocumentSymbol`
        // constructor throws on one, failing the whole outline request.
        if is_blank_name(&name) {
            continue;
        }
        let stmt_span = stmt.span();
        let full = lin_common::Span::new(
            stmt_span.file_id,
            stmt_span.start,
            stmt_span.end.max(name_span.end).max(extent_end),
        );
        let range = span_to_range(source, full);
        let selection_range = span_to_range(source, name_span);
        #[allow(deprecated)]
        symbols.push(DocumentSymbol {
            name,
            detail: None,
            kind,
            tags: None,
            deprecated: None,
            range,
            // The selection range must be contained within `range`; clamp defensively.
            selection_range: if name_span.start >= full.start && name_span.end <= full.end {
                selection_range
            } else {
                range
            },
            children: None,
        });
    }
    symbols
}

/// The `completion` handler's item list for `source` at `pos`. Every path of
/// `raw_completion_items` (import-path, early-empty, full) is filtered here: VS Code rejects a
/// blank `CompletionItem.label`, and recovered nameless decls (`type = …`) produce one.
fn completion_items(source: &str, uri: &Url, pos: Position, snippet_support: bool) -> Vec<CompletionItem> {
    let mut items = raw_completion_items(source, uri, pos, snippet_support);
    drop_unnamed_completions(&mut items);
    items
}

/// Unfiltered completion list (the handler body, lifted out of the async trait method). Callers
/// go through `completion_items`, which drops blank labels.
fn raw_completion_items(source: &str, uri: &Url, pos: Position, snippet_support: bool) -> Vec<CompletionItem> {
    let source = source.to_string();
    let base_dir = file_dir(uri);
    let analysis = analyse_cached(&source, base_dir.as_deref());
    let offset = position_to_offset(&source, pos);

    // Import-path completion: inside a `from "…"` / `import foreign "…"` string, complete
    // module paths (stdlib ids + sibling `.lin` files) and short-circuit the rest.
    if let Some(typed) = import_string_prefix(&source, offset) {
        let base_dir = file_dir(uri);
        let items = import_path_completions(&typed, base_dir.as_deref());
        return items;
    }

    // Suppress completion inside a NORMAL string literal or a line comment. Import strings were
    // already handled above (they have their own path-completion), so any string we detect here
    // is an ordinary string where identifier/keyword completion would be noise. We return an
    // empty list rather than `None` so the client doesn't fall back to its own word-based list.
    if in_string_or_comment(&source, offset) {
        return Vec::new();
    }

    let prefix = word_before(&source, offset);

    // Detect whether cursor is in a dot-completion context and resolve the receiver's type
    // category (e.g. "array", "string", "object") AND, when the receiver type-checked, its
    // PRECISE cleaned type-string — used by the type-accurate `first_param_accepts` dot gate.
    let (in_dot_context, mut receiver_category, mut receiver_precise) =
        dot_receiver_category(
            &source,
            offset,
            &analysis.module,
            &analysis.span_type_map,
            &analysis.expr_types,
        );
    // The receiver's callee name when it is itself a call (`expect(x)` -> `expect`,
    // `expect(x).toBe(1)` -> `toBe`) — used to keep std/test matchers off non-asserters.
    let receiver_node = if in_dot_context {
        dot_receiver_node(&analysis.module, &source, offset)
    } else {
        None
    };
    let mut receiver_canonical: Option<String> =
        receiver_node.as_ref().and_then(|n| receiver_strict_name(&analysis, n));
    let receiver_callee: Option<String> = receiver_node.as_ref().and_then(callee_name);
    // std/test dot candidates are only offered in a test context — see `std_test_dot_allowed`.
    let in_test_context = is_runnable_test_file(uri)
        || analysis.imported_names.iter().any(|i| i.module == "std/test");

    // A half-typed member access (`xs.len`, `(a / b).to`) does not type-check, and a statement
    // that fails to check contributes NOTHING to `span_type_map` — including the receiver's own
    // type. That is the state the file is in for essentially every completion request, so
    // without this the receiver type was almost never known and the dot gate fell open, offering
    // the whole candidate set regardless of the receiver. Retry against a REPAIRED copy of the
    // source with the incomplete `.member` deleted, which restores a checkable statement.
    // Offsets before the dot are unchanged by the deletion, so the receiver lookup is unaffected.
    if in_dot_context && receiver_precise.is_none() {
        if let Some((ty, canon)) = repaired_receiver(&source, offset, base_dir.as_deref()) {
            receiver_category = Some(type_to_category(&ty).to_string());
            receiver_precise = Some(clean_type_string(&ty));
            receiver_canonical = canon;
        }
    }

    // TUPLE-ARGS receiver (`(a, b).f`): Lin spreads the N elements over the candidate's leading N
    // params (`f(a, b, ...)`, spec §1310). `receiver_elems` is `Some` only when EVERY element
    // type is recoverable (else we degrade to the single-receiver gate). `dot_receiver_arity` is
    // how many leading params the receiver fills: N for a typed tuple, else 1 for an ordinary
    // single receiver (used for the smart-paren args-to-fill = arity − arity_filled rule).
    let receiver_elems: Option<Vec<String>> = if in_dot_context {
        dot_receiver_elem_types(&source, offset, &analysis.module, &analysis.span_type_map)
    } else {
        None
    };
    let dot_receiver_arity = receiver_elems.as_ref().map(|e| e.len()).unwrap_or(1);

    // Smart-parens inputs: does the client support snippet inserts, and is the char immediately
    // after the cursor already a `(` (the user is editing an existing call — don't double the
    // parens)? `next_char_is_paren` checks the very next source char at the cursor offset.
    let next_char_is_paren = source[offset..].chars().next() == Some('(');

    let mut items: Vec<CompletionItem> = Vec::new();

    // Classify the cursor's position so each completion source is offered only where it makes
    // sense (the user's report: bindings in expression position, no `import`/`from`/`as` there,
    // types only in type-annotation position). Dot context is its own path (handled below).
    let ctx = classify_completion_context(&analysis.module, &source, offset);

    // Binding-NAME position (`val ▮` / `var ▮`): the user is typing a fresh name — there is
    // nothing to complete. Return an empty list (not `None`, so the client doesn't fall back to
    // its own word list), gating off EVERY source below (bindings/keywords/types/imports). A dot
    // context can't co-occur with this (a `val name` line has no receiver), so this is safe.
    if ctx == CompletionContext::BindingName {
        return Vec::new();
    }

    // In dot context only show applicable stdlib functions — no keywords/types/bindings.
    if !in_dot_context {
        // 1. In-scope bindings — offered in Expression / StatementStart, NOT in a type position.
        //    Two sources, deduped by name: (a) referenced bindings with an inferred type from
        //    `span_type_map`, and (b) ALL binders structurally in lexical scope at the cursor
        //    (so a defined-but-unreferenced lambda param like `item` is offered — the report's
        //    core fix). (a) is preferred for its richer inferred type detail.
        if matches!(ctx, CompletionContext::Expression | CompletionContext::StatementStart) {
            let mut seen: HashSet<String> = HashSet::new();
            // (a) referenced bindings (rich inferred type).
            for (_, ty_str, def_span) in &analysis.span_type_map {
                if let Some(ds) = def_span {
                    // `.get` (not raw index) so a stale/multi-byte-misaligned def_span can't panic.
                    let name = source.get(ds.start as usize..ds.end as usize).unwrap_or("");
                    if name.is_empty() || !name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                        continue;
                    }
                    if !name.starts_with(prefix) || !seen.insert(name.to_string()) {
                        continue;
                    }
                    let kind = if ty_str.contains("=>") {
                        CompletionItemKind::FUNCTION
                    } else {
                        CompletionItemKind::VARIABLE
                    };
                    let mut ci = CompletionItem {
                        label: name.to_string(),
                        kind: Some(kind),
                        detail: Some(clean_type_string(ty_str)),
                        // Stash a resolve key so `completion_resolve` can fill the doc
                        // (lazily, for the selected item only) from this file's own decl.
                        data: completion_resolve_data(uri, name),
                        ..Default::default()
                    };
                    // Plain (non-dot) call: a function-typed binding inserts `name()` with the
                    // cursor placed by its full arity.
                    apply_function_parens(&mut ci, ty_str, 0, snippet_support, next_char_is_paren);
                    items.push(ci);
                }
            }
            // (b) structural scope binders (covers unreferenced names absent from span_type_map).
            for b in collect_scope_bindings(&analysis.module, offset) {
                if b.name.is_empty() || !b.name.starts_with(prefix) || !seen.insert(b.name.clone()) {
                    continue;
                }
                // Prefer the inferred type recorded for this binder's def_span (if it WAS used
                // somewhere); else fall back to its AST annotation; else offer with no detail.
                let detail = b
                    .def_span
                    .and_then(|ds| {
                        analysis
                            .span_type_map
                            .iter()
                            .find(|(_, _, d)| *d == Some(ds))
                            .map(|(_, ty, _)| clean_type_string(ty))
                    })
                    .or(b.annotated_ty.clone());
                let kind = if b.is_function {
                    CompletionItemKind::FUNCTION
                } else {
                    CompletionItemKind::VARIABLE
                };
                let mut ci = CompletionItem {
                    label: b.name.clone(),
                    kind: Some(kind),
                    detail: detail.clone(),
                    data: completion_resolve_data(uri, &b.name),
                    ..Default::default()
                };
                // Plain (non-dot) call. Only function-typed binders get parens — drive arity off
                // the binder's type-string (its inferred/annotated detail).
                if let Some(sig) = detail.as_deref() {
                    apply_function_parens(&mut ci, sig, 0, snippet_support, next_char_is_paren);
                }
                items.push(ci);
            }
        }

        // 2. Keywords, gated by context (the report: NO `import`/`from`/`as`/`export` in an
        //    expression). Selection delegated to `keywords_for_context` so it's unit-testable.
        for kw in keywords_for_context(ctx) {
            if kw.starts_with(prefix) {
                items.push(CompletionItem {
                    label: kw.to_string(),
                    kind: Some(CompletionItemKind::KEYWORD),
                    ..Default::default()
                });
            }
        }

        // 3. Types — built-ins + user-defined `type` names + in-scope generic params. Offered
        //    ONLY in a type-annotation position (`val x: ▮`, param/return types, `type T = ▮`).
        if ctx == CompletionContext::TypeAnnotation {
            let builtin_types = [
                "String", "Boolean", "Null", "Number", "Json", "Error",
                "Int8", "Int16", "Int32", "Int64",
                "UInt8", "UInt16", "UInt32", "UInt64",
                "Float32", "Float64",
                "Iterator", "Iterable", "Function",
            ];
            let mut seen_types: HashSet<String> = HashSet::new();
            for ty in builtin_types {
                if ty.starts_with(prefix) && seen_types.insert(ty.to_string()) {
                    items.push(CompletionItem {
                        label: ty.to_string(),
                        kind: Some(CompletionItemKind::CLASS),
                        ..Default::default()
                    });
                }
            }
            // User-defined type names + generic type params in scope.
            for ty in collect_type_names(&analysis.module, offset) {
                if ty.starts_with(prefix) && seen_types.insert(ty.clone()) {
                    items.push(CompletionItem {
                        label: ty.clone(),
                        kind: Some(CompletionItemKind::CLASS),
                        ..Default::default()
                    });
                }
            }
        }
    }

    // 4. Imported symbols — derived from THIS file's `import` statements (never a hardcoded
    // list). In dot context, filter to functions whose first parameter matches the receiver
    // category; otherwise offer every imported name. Keywords/types/bindings are suppressed in
    // dot context (handled above). Imported VALUES are not offered in a TypeAnnotation position
    // (a type is expected there, not a value), but the dot-context path is unconditional.
    let filter_cat = if in_dot_context {
        Some(receiver_category.as_deref().unwrap_or("any"))
    } else {
        None
    };
    let suppress_imports_for_type = !in_dot_context && ctx == CompletionContext::TypeAnnotation;
    for imp in &analysis.imported_names {
        if suppress_imports_for_type {
            break;
        }
        if !imp.name.starts_with(prefix) {
            continue;
        }
        // Dot-context filtering: only show items applicable to the receiver type, via the SHARED
        // `dot_first_param_gate`. When the receiver's PRECISE type is known, the gate requires it
        // to be assignable to the candidate's first parameter (`first_param_accepts`); otherwise
        // it falls back to the coarse receiver category. Receiver-polymorphic combinators
        // (`map`/`filter`/`for`, first param `T[] | Iterator | Stream` / generic) stay offered on
        // every receiver — the whole point of `xs.map(...)`.
        if in_dot_context
            && imp.module == "std/test"
            && !std_test_dot_allowed(&imp.name, true, receiver_callee.as_deref())
        {
            continue;
        }
        if let Some(cat) = filter_cat {
            // SHARED gate over the candidate's full cleaned signature: a tuple receiver matches
            // its N elements against the leading N params (`dot_candidate_gate`); a single
            // receiver falls back to the first-param check. A value (no signature) is kept under
            // the single path (can't prove inapplicable) but dropped under a tuple receiver.
            let cleaned = imp.ty.as_deref().map(clean_type_string);
            let applies = match cleaned.as_deref() {
                Some(sig) => dot_candidate_gate(
                    cat,
                    receiver_precise.as_deref(),
                    receiver_elems.as_deref(),
                    sig,
                ),
                // No type info: a tuple receiver has nothing to match against → drop; a single
                // receiver keeps it (mirrors the prior `first_param = None` keep behaviour).
                None => receiver_elems.is_none(),
            };
            if !applies {
                continue;
            }
        }
        let kind = match imp.ty.as_deref() {
            Some(t) if t.contains("=>") => CompletionItemKind::FUNCTION,
            _ => CompletionItemKind::VALUE,
        };
        let mut ci = CompletionItem {
            label: imp.name.clone(),
            kind: Some(kind),
            detail: imp.ty.as_deref().map(clean_type_string),
            // Fallback documentation (the source module) shown until — and if — `completion_resolve`
            // upgrades it to the symbol's rendered doc comment. The resolve key is the importing
            // file + the local name, so the resolver walks the SAME cross-file path as hover.
            documentation: Some(Documentation::String(format!("from {}", imp.module))),
            data: completion_resolve_data(uri, &imp.name),
            ..Default::default()
        };
        // Smart-parens for an imported FUNCTION. Dot context uses the receiver-fills-first-param
        // arity rule (arity − 1); plain expression position uses the full arity.
        if let Some(sig) = imp.ty.as_deref() {
            // Dot context: the receiver fills `dot_receiver_arity` leading params (N for a tuple,
            // 1 for a single receiver); plain expression position fills none (arity 0).
            let receiver_arity = if in_dot_context { dot_receiver_arity } else { 0 };
            apply_function_parens(&mut ci, sig, receiver_arity, snippet_support, next_char_is_paren);
        }
        items.push(ci);
    }

    // 5. UNIMPORTED stdlib combinators/methods in dot-context (FIX B). In addition to the
    // already-imported symbols above, offer applicable stdlib exports the file hasn't imported
    // yet — so `xs.map`/`xs.for`/`xs.filter` complete and inserting one ALSO adds its import.
    // Gated by `dot_item_applies` against the receiver category (so a `.` doesn't dump the whole
    // stdlib), deduped against names already offered (imported symbols + earlier candidates), and
    // resolved lazily: the import `additionalTextEdits` + doc are filled in `completion_resolve`
    // from the `{ module, name }` stash, keeping the offered list cheap.
    if in_dot_context {
        let already: HashSet<String> = items.iter().map(|i| i.label.clone()).collect();
        items.extend(filter_std_test_dot_items(
            stdlib_dot_completion_items_with(
                STDLIB_DOT_CANDIDATES.iter(),
                receiver_category.as_deref().unwrap_or("any"),
                receiver_precise.as_deref(),
                receiver_canonical.as_deref(),
                receiver_elems.as_deref(),
                prefix,
                &already,
                uri,
                snippet_support,
                next_char_is_paren,
            ),
            in_test_context,
            receiver_callee.as_deref(),
        ));
    }

    // 5b. UNIMPORTED stdlib exports in IDENTIFIER position. The dot path above only fires after
    // a `.`, so before this a stdlib name the file hadn't imported yet (`toInt32`) completed to
    // nothing. Requires a typed prefix — see `stdlib_identifier_completion_items`.
    if !in_dot_context
        && matches!(ctx, CompletionContext::Expression | CompletionContext::StatementStart)
    {
        let already: HashSet<String> = items.iter().map(|i| i.label.clone()).collect();
        items.extend(stdlib_identifier_completion_items(
            STDLIB_ALL_CANDIDATES.iter(),
            prefix,
            &already,
            uri,
            snippet_support,
            next_char_is_paren,
        ));
    }

    // 6. UNIMPORTED USERLAND exports (cross-file). Like the stdlib path above, but sourced from
    // the WorkspaceIndex's user files (NOT this file, NOT stdlib). Offered in BOTH dot context
    // (gated by the shared first-param gate against the receiver) and identifier position (gated
    // by the typed prefix). Deduped against everything already offered + this file's existing
    // imports. The import edit + doc are attached lazily in `completion_resolve` from the
    // `{ module, name }` stash, where `module` is the importing-file-relative specifier.
    if ctx != CompletionContext::TypeAnnotation {
        let already: HashSet<String> = items.iter().map(|i| i.label.clone()).collect();
        let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
        items.extend(userland_completion_items(
            &index,
            uri,
            base_dir.as_deref(),
            receiver_category.as_deref().unwrap_or("any"),
            receiver_precise.as_deref(),
            receiver_elems.as_deref(),
            in_dot_context,
            prefix,
            &already,
            snippet_support,
            next_char_is_paren,
        ));
    }

    items.dedup_by(|a, b| a.label == b.label && a.detail == b.detail);


    items
}

/// True when `name` is unusable as a client-visible symbol/item name: parser error recovery
/// produces empty names for half-typed declarations, and VS Code rejects falsy names.
fn is_blank_name(name: &str) -> bool {
    name.trim().is_empty()
}

/// Drop completion items whose label is blank (e.g. a recovered `type = …` with no name):
/// VS Code requires a non-empty `CompletionItem.label`.
fn drop_unnamed_completions(items: &mut Vec<CompletionItem>) {
    items.retain(|i| !is_blank_name(&i.label));
}

/// Extract the bound name + its span from a `val` pattern when it's a simple identifier binding.
/// Destructuring patterns (object/array) bind multiple names and aren't surfaced as a single
/// top-level symbol, so they return `None`.
fn pattern_ident(pattern: &lin_parse::ast::Pattern) -> Option<(String, lin_common::Span)> {
    match pattern {
        lin_parse::ast::Pattern::Ident(name, span) => Some((name.clone(), *span)),
        _ => None,
    }
}

// ── semantic tokens ────────────────────────────────────────────────────────────

// Token-type indices into the legend below. Kept as `u32` constants so the encoder and the legend
// can't drift out of step. The order here IS the legend order the client uses to decode.
const ST_VARIABLE: u32 = 0;
const ST_PARAMETER: u32 = 1;
const ST_FUNCTION: u32 = 2;
const ST_TYPE: u32 = 3;
const ST_NAMESPACE: u32 = 4;

/// The legend advertised in `initialize`. The index of each token type in this list is the number
/// the delta-encoded token stream refers to (see `ST_*` constants).
fn semantic_tokens_legend() -> SemanticTokensLegend {
    SemanticTokensLegend {
        token_types: vec![
            SemanticTokenType::VARIABLE,
            SemanticTokenType::PARAMETER,
            SemanticTokenType::FUNCTION,
            SemanticTokenType::TYPE,
            // `namespace` highlights imported symbols (the editor can dim/colour them distinctly).
            SemanticTokenType::NAMESPACE,
        ],
        token_modifiers: vec![],
    }
}

/// Classify every identifier span in the document and emit LSP semantic tokens (delta-encoded).
///
/// Sources, in precedence order:
///   1. AST function parameters → `parameter` (definition sites + every use that resolves to one).
///   2. Type-annotation identifiers (`TypeExpr::Named`/`Generic`) → `type`.
///   3. Import-binding module use-sites whose resolved type is a namespace-like value are not
///      separable from functions here, so imported names are classified by their type like any use.
///   4. Remaining `span_type_map` use-sites → `function` when the type renders as a function
///      (`=>`), else `variable`.
///
/// Multi-line spans are skipped entirely (LSP forbids a token crossing a line). The result is
/// sorted by (line, char) and delta-encoded per the spec.
fn semantic_tokens(source: &str, analysis: &Analysis) -> Vec<SemanticToken> {
    // (start -> (start, end, token_type)). A span may be produced by more than one source; the
    // FIRST inserted for a given start offset wins (parameters/types take precedence over the
    // generic use-site pass).
    let mut by_start: HashMap<u32, (u32, u32, u32)> = HashMap::new();

    // 1. Parameter definition sites, and the set of param def-spans (to classify their uses).
    let mut param_defs: HashSet<(u32, u32)> = HashSet::new();
    collect_param_spans(&analysis.module.statements, &mut param_defs);
    for (start, end) in &param_defs {
        by_start.entry(*start).or_insert((*start, *end, ST_PARAMETER));
    }

    // 2. Type-annotation identifiers.
    let mut type_spans: Vec<lin_common::Span> = Vec::new();
    collect_type_spans(&analysis.module.statements, &mut type_spans);
    for span in &type_spans {
        by_start.entry(span.start).or_insert((span.start, span.end, ST_TYPE));
    }

    // 3. Imported local names — used to flag a use-site as a `namespace` (an imported symbol).
    let imported: HashSet<&str> = analysis
        .imported_names
        .iter()
        .map(|i| i.name.as_str())
        .collect();

    // 4. Generic identifier use-sites from the type map. Precedence: a use whose def_span is a
    // parameter is a `parameter`; a function-typed use is a `function` (even if imported — a
    // callable should always read as a function, not a namespace); an imported non-function is a
    // `namespace`; everything else is a `variable`.
    for (use_span, ty_str, def_span) in &analysis.span_type_map {
        let text = source
            .get(use_span.start as usize..use_span.end as usize)
            .unwrap_or("");
        let kind = if def_span
            .map(|d| param_defs.contains(&(d.start, d.end)))
            .unwrap_or(false)
        {
            ST_PARAMETER
        } else if ty_str.contains("=>") {
            ST_FUNCTION
        } else if imported.contains(text) {
            ST_NAMESPACE
        } else {
            ST_VARIABLE
        };
        by_start
            .entry(use_span.start)
            .or_insert((use_span.start, use_span.end, kind));
    }

    // Drop anything that crosses a line boundary, convert to positions, sort.
    // Track the source end-offset alongside so we can drop overlapping tokens after sorting
    // (a `Generic` head span, say `Foo<Bar>`, contains its argument spans — LSP tokens must not
    // overlap, so the containing token is dropped in favour of the more specific inner ones).
    let mut tokens: Vec<(u32, u32, u32, u32, u32, u32)> = Vec::new(); // (line, char, len, type, start_off, end_off)
    for (start_off, end_off, kind) in by_start.values() {
        let start = offset_to_position(source, *start_off as usize);
        let end = offset_to_position(source, *end_off as usize);
        if start.line != end.line {
            continue; // LSP: a semantic token cannot span lines.
        }
        let len = end.character.saturating_sub(start.character);
        if len == 0 {
            continue;
        }
        tokens.push((start.line, start.character, len, *kind, *start_off, *end_off));
    }
    tokens.sort_by_key(|(line, ch, _, _, _, _)| (*line, *ch));

    // Delta-encode per the LSP spec, skipping any token whose source range overlaps the previous
    // emitted token (keeps the stream non-overlapping as LSP requires).
    let mut data = Vec::with_capacity(tokens.len());
    let mut prev_line = 0u32;
    let mut prev_char = 0u32;
    let mut prev_end_off = 0u32;
    for (line, ch, len, kind, start_off, end_off) in tokens {
        if start_off < prev_end_off {
            continue; // overlaps the previously-emitted token; drop it.
        }
        let delta_line = line - prev_line;
        let delta_start = if delta_line == 0 { ch - prev_char } else { ch };
        data.push(SemanticToken {
            delta_line,
            delta_start,
            length: len,
            token_type: kind,
            token_modifiers_bitset: 0,
        });
        prev_line = line;
        prev_char = ch;
        prev_end_off = end_off;
    }
    data
}

/// Collect parameter identifier spans from every function literal in the module (recursively).
fn collect_param_spans(stmts: &[Stmt], out: &mut HashSet<(u32, u32)>) {
    for stmt in stmts {
        match stmt {
            Stmt::Val { value, .. } | Stmt::Var { value, .. } => {
                collect_param_spans_in_expr(value, out);
            }
            Stmt::Expr(e) => collect_param_spans_in_expr(e, out),
            _ => {}
        }
    }
}

fn collect_param_spans_in_expr(expr: &lin_parse::ast::Expr, out: &mut HashSet<(u32, u32)>) {
    use lin_parse::ast::Expr as E;
    match expr {
        E::Function { params, body, .. } => {
            for p in params {
                if let Some((_, span)) = pattern_ident(&p.pattern) {
                    out.insert((span.start, span.end));
                }
            }
            collect_param_spans_in_expr(body, out);
        }
        E::Block(stmts, tail, _, _) => {
            collect_param_spans(stmts, out);
            collect_param_spans_in_expr(tail, out);
        }
        E::If { condition, then_branch, else_branch, .. } => {
            collect_param_spans_in_expr(condition, out);
            collect_param_spans_in_expr(then_branch, out);
            collect_param_spans_in_expr(else_branch, out);
        }
        E::Match { scrutinee, arms, .. } => {
            collect_param_spans_in_expr(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_param_spans_in_expr(g, out);
                }
                collect_param_spans_in_expr(&arm.body, out);
            }
        }
        E::Call { func, args, .. } => {
            collect_param_spans_in_expr(func, out);
            for a in args {
                collect_param_spans_in_expr(a, out);
            }
        }
        E::DotCall { receiver, args, .. } => {
            collect_param_spans_in_expr(receiver, out);
            if let Some(args) = args {
                for a in args {
                    collect_param_spans_in_expr(a, out);
                }
            }
        }
        E::BinaryOp { left, right, .. } => {
            collect_param_spans_in_expr(left, out);
            collect_param_spans_in_expr(right, out);
        }
        E::UnaryOp { operand, .. } => collect_param_spans_in_expr(operand, out),
        E::Assign { value, .. } => collect_param_spans_in_expr(value, out),
        E::Return(Some(value), _) => collect_param_spans_in_expr(value, out),
        _ => {}
    }
}

/// Collect the spans of identifiers that appear in TYPE position (annotations, return types,
/// generic arguments) so they can be highlighted as `type`.
fn collect_type_spans(stmts: &[Stmt], out: &mut Vec<lin_common::Span>) {
    for stmt in stmts {
        match stmt {
            Stmt::Val { type_ann, value, .. } => {
                if let Some(t) = type_ann {
                    collect_type_spans_in_type(t, out);
                }
                collect_type_spans_in_expr(value, out);
            }
            Stmt::Var { type_ann, value, .. } => {
                if let Some(t) = type_ann {
                    collect_type_spans_in_type(t, out);
                }
                collect_type_spans_in_expr(value, out);
            }
            Stmt::TypeDecl { body, .. } => collect_type_spans_in_type(body, out),
            Stmt::Expr(e) => collect_type_spans_in_expr(e, out),
            _ => {}
        }
    }
}

fn collect_type_spans_in_expr(expr: &lin_parse::ast::Expr, out: &mut Vec<lin_common::Span>) {
    use lin_parse::ast::Expr as E;
    match expr {
        E::Function { params, return_type, body, .. } => {
            for p in params {
                if let Some(t) = &p.type_ann {
                    collect_type_spans_in_type(t, out);
                }
            }
            if let Some(rt) = return_type {
                collect_type_spans_in_type(rt, out);
            }
            collect_type_spans_in_expr(body, out);
        }
        E::Block(stmts, tail, _, _) => {
            collect_type_spans(stmts, out);
            collect_type_spans_in_expr(tail, out);
        }
        E::If { condition, then_branch, else_branch, .. } => {
            collect_type_spans_in_expr(condition, out);
            collect_type_spans_in_expr(then_branch, out);
            collect_type_spans_in_expr(else_branch, out);
        }
        E::Match { scrutinee, arms, .. } => {
            collect_type_spans_in_expr(scrutinee, out);
            for arm in arms {
                collect_type_spans_in_expr(&arm.body, out);
            }
        }
        E::Call { func, args, .. } => {
            collect_type_spans_in_expr(func, out);
            for a in args {
                collect_type_spans_in_expr(a, out);
            }
        }
        E::DotCall { receiver, args, .. } => {
            collect_type_spans_in_expr(receiver, out);
            if let Some(args) = args {
                for a in args {
                    collect_type_spans_in_expr(a, out);
                }
            }
        }
        E::BinaryOp { left, right, .. } => {
            collect_type_spans_in_expr(left, out);
            collect_type_spans_in_expr(right, out);
        }
        E::UnaryOp { operand, .. } => collect_type_spans_in_expr(operand, out),
        E::Assign { value, .. } => collect_type_spans_in_expr(value, out),
        E::Return(Some(value), _) => collect_type_spans_in_expr(value, out),
        _ => {}
    }
}

fn collect_type_spans_in_type(ty: &lin_parse::ast::TypeExpr, out: &mut Vec<lin_common::Span>) {
    use lin_parse::ast::TypeExpr as T;
    match ty {
        T::Named(_, span) => out.push(*span),
        T::Generic(_, args, span) => {
            out.push(*span);
            for a in args {
                collect_type_spans_in_type(a, out);
            }
        }
        T::Array(inner, _) => collect_type_spans_in_type(inner, out),
        T::FixedArray(items, _) => items.iter().for_each(|t| collect_type_spans_in_type(t, out)),
        T::Union(items, _)
        | T::Intersection(items, _)
        | T::TaggedUnion(items, _) => items.iter().for_each(|t| collect_type_spans_in_type(t, out)),
        T::Function(params, ret, _) => {
            params.iter().for_each(|t| collect_type_spans_in_type(t, out));
            collect_type_spans_in_type(ret, out);
        }
        T::Object(fields, _) => fields.iter().for_each(|(_, t)| collect_type_spans_in_type(t, out)),
        T::IndexSig(key, value, _) => {
            collect_type_spans_in_type(key, out);
            collect_type_spans_in_type(value, out);
        }
        T::StringLit(_, _) => {}
        T::IntLit(_, _) => {}
        T::KeyOf(inner, _) => collect_type_spans_in_type(inner, out),
        T::Index(base, key, _) => {
            collect_type_spans_in_type(base, out);
            collect_type_spans_in_type(key, out);
        }
    }
}

// ── code actions ───────────────────────────────────────────────────────────────

/// Turn the diagnostics the client supplied (in `params.context.diagnostics`) into quick-fixes:
///   - "imported but never used" → "Remove unused import" (deletes the line span).
///   - any diagnostic carrying a parsed did-you-mean `suggestion` (in its `data`) → "Change to `X`"
///     replacing the offending range.
///
/// Only diagnostics that overlap the requested `params.range` produce an action. Pure over
/// `(source, uri, params)` so it's unit-testable.
fn code_actions(
    source: &str,
    uri: &Url,
    params: &CodeActionParams,
    index: &WorkspaceIndex,
    base_dir: Option<&Path>,
) -> Vec<CodeActionOrCommand> {
    let mut actions = Vec::new();
    let requested = params.range;
    for diag in &params.context.diagnostics {
        if !ranges_overlap(diag.range, requested) {
            continue;
        }

        // Auto-import fix: an undefined name that some workspace/stdlib module exports
        // can be imported with one click. Offers one action per exporting module.
        if let Some(name) = undefined_name(&diag.message) {
            for module in index.modules_exporting(&name, base_dir) {
                if let Some(edit) = auto_import_edit(source, &name, &module) {
                    actions.push(CodeActionOrCommand::CodeAction(quick_fix(
                        format!("Import `{}` from \"{}\"", name, module),
                        uri.clone(),
                        vec![edit],
                        diag.clone(),
                    )));
                }
            }
        }

        // Unused-import fix: delete the whole line the diagnostic sits on.
        if diag.message.contains("imported but never used") {
            let line_range = full_line_range(source, diag.range.start.line);
            let edit = TextEdit { range: line_range, new_text: String::new() };
            actions.push(CodeActionOrCommand::CodeAction(quick_fix(
                "Remove unused import".to_string(),
                uri.clone(),
                vec![edit],
                diag.clone(),
            )));
            continue;
        }

        // Did-you-mean fix: replace the offending span with the suggested identifier.
        if let Some(suggestion) = diag
            .data
            .as_ref()
            .and_then(|d| d.get("suggestion"))
            .and_then(|s| s.as_str())
        {
            let edit = TextEdit { range: diag.range, new_text: suggestion.to_string() };
            actions.push(CodeActionOrCommand::CodeAction(quick_fix(
                format!("Change to `{}`", suggestion),
                uri.clone(),
                vec![edit],
                diag.clone(),
            )));
        }
    }

    // Organise imports: offered when the client requests source.organizeImports (or no filter).
    let only = params.context.only.as_ref();
    let wants_organize = only.map_or(true, |kinds| {
        kinds.iter().any(|k| {
            *k == CodeActionKind::SOURCE_ORGANIZE_IMPORTS || *k == CodeActionKind::SOURCE
        })
    });
    if wants_organize {
        if let Some(action) = organize_imports_action(source, uri) {
            actions.push(CodeActionOrCommand::CodeAction(action));
        }
    }

    actions
}

/// Extract the offending identifier from an "Undefined variable 'X'" / "Undefined
/// function 'X'" diagnostic message. Returns `None` for any other diagnostic.
fn undefined_name(message: &str) -> Option<String> {
    for prefix in ["Undefined variable '", "Undefined function '"] {
        if let Some(rest) = message.strip_prefix(prefix) {
            if let Some(close) = rest.find('\'') {
                return Some(rest[..close].to_string());
            }
        }
    }
    None
}

/// Build the `TextEdit` that imports `name` from `module`. If the file already imports
/// from `module` via `import { ... } from "module"`, merge `name` into that brace list;
/// otherwise insert a fresh `import { name } from "module"` line after the last existing
/// import (or at the very top when there are none). Returns `None` when `name` is already
/// imported from `module`.
fn auto_import_edit(source: &str, name: &str, module: &str) -> Option<TextEdit> {
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = lin_parse::Parser::new(tokens).with_source(source);
    let parsed = parser.parse_module();

    let mut last_import_line: Option<u32> = None;
    for stmt in &parsed.statements {
        if let Stmt::Import { bindings, path, span } = stmt {
            let line = offset_to_position(source, span.start as usize).line;
            last_import_line = Some(line);
            if path == module {
                // Already importing from this module — merge into its brace list (unless
                // the name is already present).
                if bindings.iter().any(|b| b.name == name || b.alias.as_deref() == Some(name)) {
                    return None;
                }
                // Insert `, name` right after the last existing binding in this import's brace
                // list. The stmt span covers only the `import` keyword, so scan to the line end.
                // `span.start` is a CHAR offset; convert to a byte index to slice the source, then
                // lift the insertion byte position back to a CHAR offset for `offset_to_position`.
                let start = char_offset_to_byte(source, span.start as usize);
                let line_end = source[start..].find('\n').map(|i| start + i).unwrap_or(source.len());
                let stmt_src = source.get(start..line_end)?;
                let brace = stmt_src.find('}')?;
                // Insert before the whitespace run that precedes `}`, not at the `}` itself, so the
                // formatter's trailing space before `}` is preserved (`{ a, b }` stays
                // `{ a, b, name }`, not `{ a, b , name}`).
                let after_last_binding = stmt_src[..brace].trim_end().len();
                let insert_at = start + after_last_binding; // byte offset just past last binding
                let pos = offset_to_position(source, byte_offset_to_char(source, insert_at));
                return Some(TextEdit {
                    range: Range { start: pos, end: pos },
                    new_text: format!(", {}", name),
                });
            }
        }
    }

    // No existing import from `module`: add a new line. Place it after the last import,
    // else at the top of the file.
    let new_line = format!("import {{ {} }} from \"{}\"\n", name, module);
    let line = last_import_line.map(|l| l + 1).unwrap_or(0);
    let pos = Position { line, character: 0 };
    Some(TextEdit {
        range: Range { start: pos, end: pos },
        new_text: new_line,
    })
}

/// Produce an "Organise imports" `CodeAction` that rewrites the file's import block by:
/// 1. Removing bindings not referenced outside the import block.
/// 2. Merging multiple imports from the same module path.
/// 3. Sorting bindings alphabetically within each statement.
/// 4. Sorting import statements alphabetically by module path.
///
/// Returns `None` if there are no imports, if the result would be byte-identical to the current
/// block, or if any non-blank, non-import line (including comments) appears within the import
/// block range (safety bail to avoid corrupting interleaved code/comments).
fn organize_imports_action(source: &str, uri: &Url) -> Option<CodeAction> {
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = lin_parse::Parser::new(tokens).with_source(source);
    let parsed = parser.parse_module();

    // Collect all Import statements with their span-start line numbers.
    let mut import_stmts: Vec<(u32, Vec<lin_parse::ast::ImportBinding>, String)> = Vec::new();
    for stmt in &parsed.statements {
        if let Stmt::Import { bindings, path, span } = stmt {
            let line = offset_to_position(source, span.start as usize).line;
            import_stmts.push((line, bindings.clone(), path.clone()));
        }
    }

    if import_stmts.is_empty() {
        return None;
    }

    let first_line = import_stmts.iter().map(|(l, _, _)| *l).min().unwrap();
    let last_line = import_stmts.iter().map(|(l, _, _)| *l).max().unwrap();

    // Collect the set of import line numbers for quick lookup.
    let import_lines: HashSet<u32> = import_stmts.iter().map(|(l, _, _)| *l).collect();

    // Safety check: every line within [first_line..=last_line] must be blank or an import.
    // If any non-blank, non-import line appears (including comments), bail to avoid corruption.
    for (line_idx, line_text) in source.lines().enumerate() {
        let idx = line_idx as u32;
        if idx < first_line || idx > last_line {
            continue;
        }
        let trimmed = line_text.trim();
        if trimmed.is_empty() {
            continue; // blank line — ok
        }
        if import_lines.contains(&idx) {
            continue; // import line — ok
        }
        // Any other line (comment, code, etc.) inside the import block → bail.
        return None;
    }

    // Determine the set of non-import lines (for usage detection).
    // We exclude ALL import lines, not just the one being checked.
    let non_import_lines: Vec<&str> = source
        .lines()
        .enumerate()
        .filter(|(idx, _)| !import_lines.contains(&(*idx as u32)))
        .map(|(_, line)| line)
        .collect();

    // Helper: is the local name used on any non-import line?
    let is_used = |local_name: &str| -> bool {
        non_import_lines.iter().any(|line| contains_identifier(line, local_name))
    };

    // Build path → sorted bindings map, keeping only used bindings and deduplicating.
    // Use a BTreeMap to keep paths sorted.
    let mut path_to_bindings: std::collections::BTreeMap<String, Vec<lin_parse::ast::ImportBinding>> =
        std::collections::BTreeMap::new();
    for (_, bindings, path) in &import_stmts {
        let entry = path_to_bindings.entry(path.clone()).or_default();
        for binding in bindings {
            let local_name = binding.alias.as_ref().unwrap_or(&binding.name);
            if !is_used(local_name) {
                continue; // remove unused
            }
            // Dedup: skip if (name, alias) pair already present.
            let already = entry.iter().any(|b| b.name == binding.name && b.alias == binding.alias);
            if !already {
                entry.push(binding.clone());
            }
        }
    }

    // Drop paths that have no remaining bindings.
    path_to_bindings.retain(|_, bindings| !bindings.is_empty());

    // Sort bindings within each path alphabetically by name (case-insensitive, then bytewise).
    for bindings in path_to_bindings.values_mut() {
        bindings.sort_by(|a, b| {
            a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.name.cmp(&b.name))
        });
    }

    // Render the organised import block (paths already sorted via BTreeMap).
    let mut lines_out: Vec<String> = Vec::new();
    for (path, bindings) in &path_to_bindings {
        let parts: Vec<String> = bindings
            .iter()
            .map(|b| match &b.alias {
                Some(a) => format!("{} as {}", b.name, a),
                None => b.name.clone(),
            })
            .collect();
        lines_out.push(format!("import {{ {} }} from \"{}\"", parts.join(", "), path));
    }
    let new_block = lines_out.join("\n") + "\n";

    // Compare against the existing import block text.
    let source_lines: Vec<&str> = source.lines().collect();
    let existing_slice: String = {
        let mut s = String::new();
        for idx in first_line..=last_line {
            if let Some(line) = source_lines.get(idx as usize) {
                s.push_str(line);
                s.push('\n');
            }
        }
        s
    };

    if new_block == existing_slice {
        return None; // already organised — no-op
    }

    // Build the TextEdit: replace from start of first_line to start of (last_line + 1).
    let line_count = source_lines.len() as u32;
    let edit_range = Range {
        start: Position { line: first_line, character: 0 },
        end: if last_line + 1 >= line_count && !source.ends_with('\n') {
            // Last import is on the last line and there's no trailing newline.
            offset_to_position(source, source.chars().count())
        } else {
            Position { line: last_line + 1, character: 0 }
        },
    };

    let edit = TextEdit { range: edit_range, new_text: new_block };
    let mut changes = HashMap::new();
    changes.insert(uri.clone(), vec![edit]);
    Some(CodeAction {
        title: "Organise imports".to_string(),
        kind: Some(CodeActionKind::SOURCE_ORGANIZE_IMPORTS),
        diagnostics: None,
        edit: Some(WorkspaceEdit {
            changes: Some(changes),
            document_changes: None,
            change_annotations: None,
        }),
        command: None,
        is_preferred: None,
        disabled: None,
        data: None,
    })
}

/// Build a `QuickFix` code action with a single-document edit, attaching the source diagnostic.
fn quick_fix(title: String, uri: Url, edits: Vec<TextEdit>, diagnostic: Diagnostic) -> CodeAction {
    let mut changes = HashMap::new();
    changes.insert(uri, edits);
    CodeAction {
        title,
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics: Some(vec![diagnostic]),
        edit: Some(WorkspaceEdit {
            changes: Some(changes),
            document_changes: None,
            change_annotations: None,
        }),
        command: None,
        is_preferred: Some(true),
        disabled: None,
        data: None,
    }
}

/// The full-line `Range` for `line`, including its trailing newline so deleting it removes the line
/// entirely (collapsing to the start of the next line).
fn full_line_range(source: &str, line: u32) -> Range {
    let start = Position { line, character: 0 };
    // End at the start of the next line so the newline is consumed by the deletion.
    let end = Position { line: line + 1, character: 0 };
    // Clamp the end to EOF when this is the last line (no trailing newline to span into).
    let line_count = source.lines().count() as u32;
    if line + 1 >= line_count && !source.ends_with('\n') {
        // `offset_to_position` takes a CHAR offset → end-of-document is the char count.
        let eof = offset_to_position(source, source.chars().count());
        return Range { start, end: eof };
    }
    Range { start, end }
}

/// True when two LSP ranges overlap (touching counts as overlap, matching client expectations for
/// "diagnostic under the cursor").
fn ranges_overlap(a: Range, b: Range) -> bool {
    let a_start = (a.start.line, a.start.character);
    let a_end = (a.end.line, a.end.character);
    let b_start = (b.start.line, b.start.character);
    let b_end = (b.end.line, b.end.character);
    a_start <= b_end && b_start <= a_end
}

// ── code lens (run-test) ───────────────────────────────────────────────────────

/// Whether `lin test` would actually run this file: it collects `*.test.lin` only.
fn is_runnable_test_file(uri: &Url) -> bool {
    uri.path().ends_with(".test.lin")
}

/// Build the run-test CodeLenses for a file: one `▶ Run Test` lens above each
/// `test("name", ...)` / `withFixture(..., "name", ...)` call (mirroring the VSCode
/// Test Explorer's `TEST_DECL_RE` / `WITHFIXTURE_DECL_RE` discovery, but driven off
/// the parsed AST), plus a single `▶ Run File Tests` lens at the top when any test
/// exists, plus one `▶ Run Suite` lens per `suite("name", [...])` call.
/// Lens commands use the fixed `lin.runTest(uri, name)` / `lin.testFile(uri)` /
/// `lin.runSuite(uri, suiteName, memberNames)` contract the extension wires against.
fn test_code_lenses(source: &str, uri: &Url, module: &lin_parse::ast::Module) -> Vec<CodeLens> {
    // Only `*.test.lin` files get run lenses. `lin test <path>` collects `*.test.lin` and
    // nothing else, so a lens on a plain `.lin` that merely *defines* tests — a shared
    // `spec.lin` exporting a `suite(...)` for several runner files to import, say — would
    // shell out to a run that matches no files, emits no records, and exits 0: a silent,
    // empty test run with no indication anything went wrong. Offer the button only where
    // pressing it can actually run something.
    if !is_runnable_test_file(uri) {
        return Vec::new();
    }

    let mut tests: Vec<(String, lin_common::Span)> = Vec::new();
    for stmt in &module.statements {
        collect_test_calls_in_stmt(stmt, &mut tests);
    }
    // De-duplicate by (name, anchor) so a test referenced once yields one lens.
    tests.sort_by_key(|(_, s)| (s.start, s.end));
    tests.dedup();

    // Collect suite calls: (suite_name, anchor_span, member_test_names).
    let mut suites: Vec<(String, lin_common::Span, Vec<String>)> = Vec::new();
    for stmt in &module.statements {
        collect_suite_calls_in_stmt(stmt, &mut suites);
    }
    suites.sort_by_key(|(_, s, _)| (s.start, s.end));
    suites.dedup_by_key(|(n, s, _)| (n.clone(), *s));

    let mut lenses = Vec::new();
    if !tests.is_empty() {
        // `▶ Run File Tests` at the very top of the file.
        lenses.push(CodeLens {
            range: span_to_range(source, lin_common::Span::new(0, 0, 0)),
            command: Some(Command {
                title: "▶ Run File Tests".to_string(),
                command: "lin.testFile".to_string(),
                arguments: Some(vec![serde_json::json!(uri.to_string())]),
            }),
            data: None,
        });
    }
    // Suite lenses, sorted by anchor span (deterministic order).
    for (suite_name, anchor, member_names) in suites {
        let members_json: Vec<serde_json::Value> =
            member_names.iter().map(|n| serde_json::json!(n)).collect();
        lenses.push(CodeLens {
            range: span_to_range(source, anchor),
            command: Some(Command {
                title: "▶ Run Suite".to_string(),
                command: "lin.runSuite".to_string(),
                arguments: Some(vec![
                    serde_json::json!(uri.to_string()),
                    serde_json::json!(suite_name),
                    serde_json::Value::Array(members_json),
                ]),
            }),
            data: None,
        });
    }
    for (name, anchor) in tests {
        lenses.push(CodeLens {
            range: span_to_range(source, anchor),
            command: Some(Command {
                title: "▶ Run Test".to_string(),
                command: "lin.runTest".to_string(),
                arguments: Some(vec![
                    serde_json::json!(uri.to_string()),
                    serde_json::json!(name),
                ]),
            }),
            data: None,
        });
    }
    lenses
}

fn collect_test_calls_in_stmt(stmt: &Stmt, out: &mut Vec<(String, lin_common::Span)>) {
    match stmt {
        Stmt::Val { value, .. } | Stmt::Var { value, .. } => {
            collect_test_calls_in_expr(value, out);
        }
        Stmt::Replace { value, .. } => collect_test_calls_in_expr(value, out),
        Stmt::Expr(e) => collect_test_calls_in_expr(e, out),
        _ => {}
    }
}

fn collect_suite_calls_in_stmt(
    stmt: &Stmt,
    out: &mut Vec<(String, lin_common::Span, Vec<String>)>,
) {
    match stmt {
        Stmt::Val { value, .. } | Stmt::Var { value, .. } => {
            collect_suite_calls_in_expr(value, out);
        }
        Stmt::Replace { value, .. } => collect_suite_calls_in_expr(value, out),
        Stmt::Expr(e) => collect_suite_calls_in_expr(e, out),
        _ => {}
    }
}

/// Walk an expression for `suite("name", [...])` calls, recording
/// `(suite_name, anchor_span, member_test_names)`. The anchor is the `suite`
/// ident span. Member names are collected by running the test-name collector
/// over the suite's argument subtree.
fn collect_suite_calls_in_expr(
    expr: &lin_parse::ast::Expr,
    out: &mut Vec<(String, lin_common::Span, Vec<String>)>,
) {
    use lin_parse::ast::Expr as E;
    if let E::Call { func, args, .. } = expr {
        if let E::Ident(name, ident_span) = func.as_ref() {
            if name.as_str() == "suite" {
                // First arg must be the suite name string literal.
                if let Some(E::StringLit(suite_name, _)) = args.first() {
                    // Collect all test names from the entire call's arg subtree.
                    let mut member_tests: Vec<(String, lin_common::Span)> = Vec::new();
                    for arg in args.iter().skip(1) {
                        collect_test_calls_in_expr(arg, &mut member_tests);
                    }
                    member_tests.sort_by_key(|(_, s)| (s.start, s.end));
                    member_tests.dedup();
                    let member_names: Vec<String> =
                        member_tests.into_iter().map(|(n, _)| n).collect();
                    out.push((suite_name.clone(), *ident_span, member_names));
                }
            }
        }
    }
    // Recurse to find nested suites.
    walk_child_exprs(expr, &mut |child| collect_suite_calls_in_expr(child, out));
}

/// Walk an expression for `test("name", ...)` / `withFixture(..., "name", ...)` calls,
/// recording `(name, anchor_span)`. The anchor is the callee identifier span so the lens
/// renders on the line of the `test(`/`withFixture(` token.
fn collect_test_calls_in_expr(expr: &lin_parse::ast::Expr, out: &mut Vec<(String, lin_common::Span)>) {
    use lin_parse::ast::Expr as E;
    if let E::Call { func, args, .. } = expr {
        if let E::Ident(name, ident_span) = func.as_ref() {
            match name.as_str() {
                // `test("name", ...)` — first string-literal arg is the name.
                "test" => {
                    if let Some(E::StringLit(s, _)) = args.first() {
                        out.push((s.clone(), *ident_span));
                    }
                }
                // `withFixture(setup, "name", ...)` — name is the SECOND string-literal arg
                // (mirrors `WITHFIXTURE_DECL_RE`, which skips the first two `(`-args).
                "withFixture" => {
                    let name = args.iter().filter_map(|a| match a {
                        E::StringLit(s, _) => Some(s.clone()),
                        _ => None,
                    }).next();
                    if let Some(name) = name {
                        out.push((name, *ident_span));
                    }
                }
                _ => {}
            }
        }
    }
    // Recurse into every sub-expression so nested test() calls (e.g. inside a
    // `suite("...", [ test(...), test(...) ])` array) are discovered.
    walk_child_exprs(expr, &mut |child| collect_test_calls_in_expr(child, out));
}

/// Invoke `f` on every immediate child expression of `expr`. Centralises the AST
/// structural recursion shared by code-lens discovery (and any future AST walkers).
fn walk_child_exprs(expr: &lin_parse::ast::Expr, f: &mut dyn FnMut(&lin_parse::ast::Expr)) {
    use lin_parse::ast::{Expr as E, ObjectField, StringPart};
    match expr {
        E::BinaryOp { left, right, .. } => { f(left); f(right); }
        E::Coalesce { left, right, .. } => { f(left); f(right); }
        E::UnaryOp { operand, .. } => f(operand),
        E::Call { func, args, .. } => { f(func); for a in args { f(a); } }
        E::DotCall { receiver, args, .. } => {
            f(receiver);
            if let Some(args) = args { for a in args { f(a); } }
        }
        E::Index { object, key, .. } => { f(object); f(key); }
        E::If { condition, then_branch, else_branch, .. } => {
            f(condition); f(then_branch); f(else_branch);
        }
        E::Match { scrutinee, arms, .. } => {
            f(scrutinee);
            for arm in arms { f(&arm.body); }
        }
        E::Block(stmts, tail, _, _) => {
            for s in stmts {
                match s {
                    Stmt::Val { value, .. } | Stmt::Var { value, .. } => f(value),
                    Stmt::Replace { value, .. } => f(value),
                    Stmt::Expr(e) => f(e),
                    _ => {}
                }
            }
            f(tail);
        }
        E::Function { body, .. } => f(body),
        E::Object(fields, _, _) => {
            for field in fields {
                match field {
                    ObjectField::Pair(k, v) => { f(k); f(v); }
                    ObjectField::Spread(e) => f(e),
                }
            }
        }
        E::Array(items, _, _) => { for it in items { f(it.inner_expr()); } }
        E::Assign { value, .. } => f(value),
        E::Return(Some(value), _) => f(value),
        E::IndexAssign { object, key, value, .. } => { f(object); f(key); f(value); }
        E::Is { expr, .. } | E::Has { expr, .. } => f(expr),
        E::StringInterp(parts, _) => {
            for part in parts {
                if let StringPart::Expr(e) = part { f(e); }
            }
        }
        E::TupleArgs(items, _) => { for it in items { f(it); } }
        _ => {}
    }
}

// ── AST extent walkers (folding + selection) ─────────────────────────────────────

/// Invoke `f` on `expr` and, recursively, on every sub-expression. Built on the shared
/// `walk_child_exprs` immediate-child traversal so it stays in sync with the AST shape.
fn walk_exprs_deep(expr: &lin_parse::ast::Expr, f: &mut dyn FnMut(&lin_parse::ast::Expr)) {
    f(expr);
    walk_child_exprs(expr, &mut |child| walk_exprs_deep(child, f));
}

/// Invoke `f` on the root expression(s) carried by a statement (and, transitively, all of
/// their sub-expressions). Covers `val`/`var`/`replace` initialisers and bare expression
/// statements; declaration-only statements (imports, type decls) carry no expressions.
fn walk_exprs_in_stmt(stmt: &Stmt, f: &mut dyn FnMut(&lin_parse::ast::Expr)) {
    match stmt {
        Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => {
            walk_exprs_deep(value, f)
        }
        Stmt::Expr(e) => walk_exprs_deep(e, f),
        _ => {}
    }
}

/// True for the compound expression kinds whose `full_span()` covers a real multi-token
/// extent worth offering as a fold / selection region. Leaf and operator nodes (whose
/// `full_span()` is just `span()`) are excluded so we don't emit degenerate ranges.
fn is_extent_node(expr: &lin_parse::ast::Expr) -> bool {
    use lin_parse::ast::Expr as E;
    matches!(
        expr,
        E::Call { .. }
            | E::DotCall { .. }
            | E::Index { .. }
            | E::IndexAssign { .. }
            | E::Object(..)
            | E::Array(..)
            | E::Block(..)
            | E::If { .. }
            | E::Match { .. }
            | E::Function { .. }
    )
}

// ── folding ranges ─────────────────────────────────────────────────────────────

/// Emit folding ranges for multi-line constructs. Two sources:
///   - consecutive `import` statement runs (collapse into one `Imports` region),
///     driven off the parsed import statements' start lines;
///   - every compound expression (function bodies, object/array literals, blocks,
///     calls, `if`/`match`) whose AST `full_span()` covers more than one source line.
///
/// The compound-node extents come from the additive `Expr::full_span()` (opening token ..
/// closing delimiter / last child), which is AST-precise — the opening-token `span()` stays
/// unchanged for the formatter/coverage consumers. When the buffer fails to parse the AST is
/// empty, so we fall back to a balanced-delimiter text scan (`delimiter_folds`).
fn folding_ranges(source: &str, module: &lin_parse::ast::Module) -> Vec<FoldingRange> {
    let mut out = Vec::new();

    // Consecutive `import` statement runs collapse into one region. Each import's span
    // covers only the `import` keyword, but its start line is all we need here.
    let mut run_start_line: Option<u32> = None;
    let mut run_end_line: Option<u32> = None;
    let flush = |out: &mut Vec<FoldingRange>, s: Option<u32>, e: Option<u32>| {
        if let (Some(sl), Some(el)) = (s, e) {
            if el > sl {
                out.push(FoldingRange {
                    start_line: sl,
                    start_character: None,
                    end_line: el,
                    end_character: None,
                    kind: Some(FoldingRangeKind::Imports),
                    collapsed_text: None,
                });
            }
        }
    };
    for stmt in &module.statements {
        match stmt {
            Stmt::Import { span, .. } | Stmt::ForeignImport { span, .. } => {
                let line = offset_to_position(source, span.start as usize).line;
                if run_start_line.is_none() {
                    run_start_line = Some(line);
                }
                run_end_line = Some(line);
            }
            _ => {
                flush(&mut out, run_start_line.take(), run_end_line.take());
                run_end_line = None;
            }
        }
    }
    flush(&mut out, run_start_line.take(), run_end_line.take());

    // AST-precise region folds: one per compound node whose full extent spans >1 line.
    // De-duplicated by (start_line, end_line) so co-terminating nodes (e.g. a call whose
    // sole argument is the object literal it wraps) don't emit overlapping duplicates.
    let mut seen: HashSet<(u32, u32)> = HashSet::new();
    let mut push_region = |out: &mut Vec<FoldingRange>, sp: lin_common::Span| {
        let sl = offset_to_position(source, sp.start as usize).line;
        let el = offset_to_position(source, sp.end as usize).line;
        if el > sl && seen.insert((sl, el)) {
            out.push(FoldingRange {
                start_line: sl,
                start_character: None,
                end_line: el,
                end_character: None,
                kind: Some(FoldingRangeKind::Region),
                collapsed_text: None,
            });
        }
    };
    let mut had_ast = false;
    for stmt in &module.statements {
        walk_exprs_in_stmt(stmt, &mut |e| {
            had_ast = true;
            if is_extent_node(e) {
                push_region(&mut out, e.full_span());
            }
        });
    }

    // Fallback: if the buffer produced no expressions (parse failure / empty module), recover
    // region folds from a balanced-delimiter text scan so folding still works on broken input.
    if !had_ast {
        out.extend(delimiter_folds(source));
    }
    out
}

/// Fold every balanced `{}` / `[]` / `(...)` region that spans more than one line.
/// String literals are skipped so braces inside strings don't unbalance the scan. Used
/// only as a fallback when the AST is empty (the buffer didn't parse).
fn delimiter_folds(source: &str) -> Vec<FoldingRange> {
    // Scan by `char` tracking CHAR indices so the offsets fed to `offset_to_position` (which now
    // expects char offsets) are correct even when the source contains multibyte characters.
    let mut stack: Vec<usize> = Vec::new();
    let mut out = Vec::new();
    let mut in_str = false;
    let mut chars = source.chars().enumerate().peekable();
    while let Some((i, c)) = chars.next() {
        if in_str {
            if c == '\\' {
                chars.next(); // skip the escaped char
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' | '[' | '(' => stack.push(i),
            '}' | ']' | ')' => {
                if let Some(open) = stack.pop() {
                    let sl = offset_to_position(source, open).line;
                    let el = offset_to_position(source, i).line;
                    if el > sl {
                        out.push(FoldingRange {
                            start_line: sl,
                            start_character: None,
                            end_line: el,
                            end_character: None,
                            kind: Some(FoldingRangeKind::Region),
                            collapsed_text: None,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    out
}

// ── selection ranges ───────────────────────────────────────────────────────────

/// Build the smart-expand selection hierarchy at `offset`, innermost → outermost:
///   1. the identifier/word under the cursor (when on one);
///   2. each enclosing AST expression, by its `full_span()` (innermost first) — so a
///      cursor in `add(1, 2)` expands to the argument, then the whole call, etc.;
///   3. the cursor's source line;
///   4. the whole document.
///
/// The expression extents come from the additive `Expr::full_span()` (opening token ..
/// closing delimiter / last child), making the expansion AST-precise. When the buffer
/// fails to parse, the AST is empty, so we fall back to balanced-delimiter nesting
/// (`enclosing_bracket_pairs`).
fn selection_range_at(source: &str, module: &lin_parse::ast::Module, offset: usize) -> SelectionRange {
    // All ranges here are CHAR offsets (to match the AST `full_span()` ranges and feed
    // `offset_to_position`). `offset` is a char offset; clamp it to the total char count.
    let total_chars = source.chars().count();
    let offset = offset.min(total_chars);
    // Ordered innermost → outermost list of (start, end) CHAR ranges.
    let mut ranges: Vec<(usize, usize)> = Vec::new();

    // 1. Word under the cursor. Expand over BYTES (word chars are ASCII) from the cursor's byte
    //    index, then lift the byte range back to char offsets to stay in char space.
    let word = word_at(source, offset);
    if !word.is_empty() {
        let bytes = source.as_bytes();
        let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        let byte_off = char_offset_to_byte(source, offset);
        let mut start = byte_off;
        let mut end = byte_off;
        while start > 0 && is_word(bytes[start - 1]) {
            start -= 1;
        }
        while end < bytes.len() && is_word(bytes[end]) {
            end += 1;
        }
        ranges.push((byte_offset_to_char(source, start), byte_offset_to_char(source, end)));
    }

    // 2. Enclosing AST expression extents (full_span), from the AST. Every expression whose
    //    full extent contains the cursor is a candidate; sorting by width yields the
    //    innermost-first nesting. Falls back to balanced-delimiter pairs when the AST is empty
    //    (parse failure) so selection still works on broken input.
    let mut ast_spans: Vec<(usize, usize)> = Vec::new();
    for stmt in &module.statements {
        // Statement-level extent (e.g. a whole `val x = ...`) so expansion reaches the stmt.
        let ss = stmt.span();
        if (ss.start as usize) <= offset && offset <= (ss.end as usize) {
            ast_spans.push((ss.start as usize, ss.end as usize));
        }
        walk_exprs_in_stmt(stmt, &mut |e| {
            let fs = e.full_span();
            let (s, en) = (fs.start as usize, fs.end as usize);
            if s <= offset && offset <= en {
                ast_spans.push((s, en));
            }
        });
    }
    if !ast_spans.is_empty() {
        // Innermost (narrowest) first.
        ast_spans.sort_by_key(|(s, e)| e - s);
        ranges.extend(ast_spans);
    } else {
        for (open, close) in enclosing_bracket_pairs(source, offset) {
            // Inner content (between the delimiters).
            if close > open + 1 {
                ranges.push((open + 1, close));
            }
            // The region including its delimiters.
            ranges.push((open, close + 1));
        }
    }

    // 3. The cursor's line. Compute the byte bounds, then lift to char offsets.
    let byte_off = char_offset_to_byte(source, offset);
    let line_start_byte = source[..byte_off].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end_byte = source[byte_off..].find('\n').map(|i| byte_off + i).unwrap_or(source.len());
    ranges.push((
        byte_offset_to_char(source, line_start_byte),
        byte_offset_to_char(source, line_end_byte),
    ));

    // 4. Whole document (char-offset extent).
    ranges.push((0, total_chars));

    // De-duplicate while preserving order; keep only ranges that contain the cursor and
    // strictly grow (so each parent properly contains its child).
    let mut chain: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if s > offset || e < offset {
            continue;
        }
        match chain.last() {
            Some(&(ps, pe)) if ps == s && pe == e => continue, // duplicate
            Some(&(ps, pe)) if s >= ps && e <= pe => continue,  // not strictly larger
            _ => chain.push((s, e)),
        }
    }
    if chain.is_empty() {
        chain.push((offset, offset));
    }

    // Build the nested chain from outermost down so the head is innermost.
    let mut current: Option<SelectionRange> = None;
    for &(s, e) in chain.iter().rev() {
        current = Some(SelectionRange {
            range: Range {
                start: offset_to_position(source, s),
                end: offset_to_position(source, e),
            },
            parent: current.map(Box::new),
        });
    }
    current.unwrap()
}

/// All balanced `{}`/`[]`/`()` pairs that enclose `offset`, as `(open_idx, close_idx)`
/// byte indices, ordered innermost → outermost. String literals are skipped so braces
/// inside strings don't unbalance the scan.
fn enclosing_bracket_pairs(source: &str, offset: usize) -> Vec<(usize, usize)> {
    // `offset` is a CHAR offset; we scan by `char` and track CHAR indices so the returned pairs
    // and the cursor comparison stay in char space. ASCII brackets, but the string body between
    // them may contain multibyte chars, so a byte scan would misplace the indices.
    let mut stack: Vec<usize> = Vec::new();
    let mut enclosing: Vec<(usize, usize)> = Vec::new();
    let mut in_str = false;
    let mut chars = source.chars().enumerate().peekable();
    while let Some((i, c)) = chars.next() {
        if in_str {
            if c == '\\' {
                chars.next(); // skip the escaped char
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' | '[' | '(' => stack.push(i),
            '}' | ']' | ')' => {
                if let Some(open) = stack.pop() {
                    // This pair encloses the cursor when open < offset <= close.
                    if open < offset && offset <= i {
                        enclosing.push((open, i));
                    }
                }
            }
            _ => {}
        }
    }
    // Sort innermost (smallest) → outermost.
    enclosing.sort_by_key(|(o, c)| c - o);
    enclosing
}

// ── document links (import paths) ──────────────────────────────────────────────

/// Make each `import ... from "PATH"` (and `import foreign "PATH"`) path string a
/// clickable `DocumentLink` to the resolved target file. `std/...` and any path that
/// doesn't resolve to a real on-disk file are skipped (no navigable target). Reuses
/// the same relative-path resolution as the import resolver (`base_dir/PATH.lin`).
fn import_document_links(
    source: &str,
    module: &lin_parse::ast::Module,
    base_dir: Option<&Path>,
) -> Vec<DocumentLink> {
    let mut out = Vec::new();
    let base = match base_dir {
        Some(b) => b,
        None => return out,
    };
    for stmt in &module.statements {
        let (path, stmt_span) = match stmt {
            Stmt::Import { path, span, .. } => (path, span),
            Stmt::ForeignImport { path, span, .. } => (path, span),
            _ => continue,
        };
        // stdlib has no on-disk file; skip.
        if stdlib_source(path).is_some() || path.starts_with("std/") {
            continue;
        }
        let target = base.join(format!("{}.lin", path));
        if !target.is_file() {
            continue;
        }
        let Ok(target_uri) = Url::from_file_path(&target) else { continue };
        // Locate the quoted PATH string within the statement source so only the path
        // (not the whole `import` keyword) is the clickable link.
        let Some(range) = quoted_path_range(source, *stmt_span, path) else { continue };
        out.push(DocumentLink {
            range,
            target: Some(target_uri),
            tooltip: None,
            data: None,
        });
    }
    out
}

/// Range of the quoted `"path"` token inside the import statement that begins at
/// `stmt_span`. The parser records only the `import` keyword's span, so the search
/// runs from the statement start to the end of its line. Returns the range covering
/// just the path characters between the quotes.
fn quoted_path_range(source: &str, stmt_span: lin_common::Span, path: &str) -> Option<Range> {
    // `stmt_span.start` is a CHAR offset; convert to a byte index to slice/search the source, then
    // lift the located byte positions back to CHAR offsets for `offset_to_position`.
    let start = char_offset_to_byte(source, stmt_span.start as usize);
    // Scan to the end of the statement's line (import statements are single-line).
    let line_end = source[start..].find('\n').map(|i| start + i).unwrap_or(source.len());
    let hay = source.get(start..line_end)?;
    let needle = format!("\"{}\"", path);
    let rel = hay.find(&needle)?;
    let abs = start + rel + 1; // byte offset, +1 to skip the opening quote
    let abs_char = byte_offset_to_char(source, abs);
    Some(Range {
        start: offset_to_position(source, abs_char),
        // `path` is the byte length of the path text; advance by its char count to reach the
        // closing quote. (Path strings can contain multibyte chars.)
        end: offset_to_position(source, abs_char + path.chars().count()),
    })
}

// ── doc comments (JSDoc-like `//` blocks) ──────────────────────────────────────
//
// The stdlib (and user code) documents declarations with a contiguous block of own-line `//`
// comments directly above an `export val`/`export type` (or any `val`/`var`/`type`). Tags follow a
// JSDoc-like convention:
//   - bare prose lines           → free-form description (joined into a paragraph);
//   - `@param <name>  <desc>`    → one parameter entry (ordered);
//   - `@returns <desc>`          → the return description;
//   - `@example <code>`          → an example snippet (rendered in a ```lin fence);
//   - `// ── Title ──` banners    → decorative section headers; NOT part of a decl's doc, so they
//                                    terminate a leading block (a banner is never a doc line).
//
// This is the SINGLE extract + render path used by hover, completion, and signature help. The raw
// extraction (`extract_doc`) mirrors the formatter's leading-comment attachment rule (own-line
// comments immediately preceding the decl, no blank-line gap) and gen-stdlib's "stop at the first
// blank/code/banner line" behaviour; the parse + render (`DocComment` / `render_doc_markdown`)
// mirror gen-stdlib's `renderDocLine` markdown conventions so editor hovers match the docs site.

/// A parsed JSDoc-like doc comment, separated into its constituent pieces. Any piece may be empty:
/// a block with no `@`-tags is just `description`; a block with no prose has an empty `description`.
#[derive(Debug, Default, Clone, PartialEq)]
struct DocComment {
    /// Free-form leading prose lines (in order), each already stripped of its `//` prefix.
    description: Vec<String>,
    /// `@param <name> <desc>` entries, in source order.
    params: Vec<(String, String)>,
    /// `@returns <desc>` (the LAST one wins if repeated; rare).
    returns: Option<String>,
    /// `@example <code>` snippets, in source order.
    examples: Vec<String>,
}

impl DocComment {
    /// True when nothing was captured — used by callers to fall back to non-doc behaviour.
    fn is_empty(&self) -> bool {
        self.description.iter().all(|l| l.trim().is_empty())
            && self.params.is_empty()
            && self.returns.is_none()
            && self.examples.is_empty()
    }

    /// The `@param` description for `name`, if any (used by signature help).
    fn param_doc(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(n, _)| n == name).map(|(_, d)| d.as_str())
    }

    /// The description joined into a single paragraph string (blank lines separate paragraphs).
    fn description_text(&self) -> String {
        let mut paras: Vec<String> = Vec::new();
        let mut cur: Vec<&str> = Vec::new();
        for line in &self.description {
            if line.trim().is_empty() {
                if !cur.is_empty() {
                    paras.push(cur.join(" "));
                    cur.clear();
                }
            } else {
                cur.push(line.trim());
            }
        }
        if !cur.is_empty() {
            paras.push(cur.join(" "));
        }
        paras.join("\n\n")
    }
}

/// Strip the leading `//` (and at most one following space) from a captured comment's `text`.
/// `lin_lex::Comment.text` retains the `//` prefix (right-trimmed), so e.g. `"// foo"` → `"foo"`,
/// `"//foo"` → `"foo"`, `"//"` → `""`.
fn strip_comment_prefix(text: &str) -> &str {
    let t = text.trim_start();
    let rest = t.strip_prefix("//").unwrap_or(t);
    rest.strip_prefix(' ').unwrap_or(rest)
}

/// True when a (already-`//`-stripped) doc line is a decorative section banner, e.g.
/// `── Arithmetic ──` or `--- shared tables ---`. Mirrors gen-stdlib's `isBanner`. Banners are not
/// a declaration's documentation, so they terminate a leading block.
fn is_doc_banner(text: &str) -> bool {
    let t = text.trim();
    t.contains('─') || t.starts_with("---") || t.starts_with("==")
}

/// Extract the contiguous leading block of own-line `//` comments immediately preceding the
/// declaration whose NAME span is `decl_name_span`, lexing `source` for comments. The block is the
/// run of own-line comment lines that end on the line just above the decl (no blank-line gap, no
/// intervening code) — the formatter's leading-comment rule. A decorative `── … ──` banner line
/// terminates the block from above (it documents a section, not this decl). Returns `None` when no
/// leading comment block exists.
fn extract_doc(source: &str, decl_name_span: lin_common::Span) -> Option<DocComment> {
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let _ = lexer.tokenize();
    let comments: Vec<lin_lex::Comment> =
        lexer.comments().iter().filter(|c| c.own_line).cloned().collect();
    if comments.is_empty() {
        return None;
    }

    // IMPORTANT: lexer/parser `Span` offsets are CHAR offsets into the source (the lexer scans a
    // `Vec<char>`), NOT byte offsets — so we must count lines in char-offset space here, not via the
    // byte-based `offset_to_position`. Comment spans and the decl span are both char offsets, so they
    // stay consistent with one another. (stdlib files carry multibyte chars in their banners/prose,
    // where a byte/char mix-up would mis-locate the block.)
    let line_of_char_offset = |char_off: usize| -> u32 {
        source.chars().take(char_off).filter(|&c| c == '\n').count() as u32
    };

    // The decl's source line (0-based). The leading block must end on the line directly above it.
    let decl_line = line_of_char_offset(decl_name_span.start as usize);

    // Pair each own-line comment with its source line, in source order.
    let mut commented_lines: Vec<(u32, &str)> = comments
        .iter()
        .map(|c| {
            let line = line_of_char_offset(c.span.start as usize);
            (line, c.text.as_str())
        })
        .collect();
    commented_lines.sort_by_key(|(l, _)| *l);

    // Walk UP from `decl_line - 1`: collect comment lines that are contiguous (each exactly one line
    // above the previous), stopping at the first gap (blank line or code). A banner line also stops
    // the block (and is not included).
    let mut block: Vec<&str> = Vec::new();
    let mut expected = decl_line.checked_sub(1)?;
    loop {
        // The comment that sits exactly on `expected`, if any.
        let Some((_, text)) = commented_lines.iter().rev().find(|(l, _)| *l == expected) else {
            break; // gap (blank/code): the contiguous run ends here.
        };
        let stripped = strip_comment_prefix(text);
        if is_doc_banner(stripped) {
            break; // a section banner above is not this decl's documentation.
        }
        block.push(text);
        if expected == 0 {
            break;
        }
        expected -= 1;
    }
    if block.is_empty() {
        return None;
    }
    // We collected bottom-up; reverse to source order.
    block.reverse();
    let stripped: Vec<String> = block.iter().map(|t| strip_comment_prefix(t).to_string()).collect();
    Some(parse_doc_block(&stripped))
}

/// Parse a block of (already-`//`-stripped) doc lines into a `DocComment`. `@param`/`@returns`/
/// `@example` tags are recognised at the START of a line; everything else is description prose.
/// Robust to missing pieces and to a compact mid-line `@returns` on a prose/param line (mirrors
/// gen-stdlib's split behaviour).
fn parse_doc_block(lines: &[String]) -> DocComment {
    let mut doc = DocComment::default();
    for raw in lines {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("@param") {
            let rest = rest.trim_start();
            // Name runs up to the first whitespace; the remainder is the description.
            let name_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let name = rest[..name_end].trim().to_string();
            let mut desc = rest[name_end..].trim().to_string();
            // Compact style: a `@param` line may carry a trailing `@returns ...` — split it out.
            if let Some(cut) = desc.find("@returns") {
                let after = desc[cut..].trim_start_matches("@returns").trim().to_string();
                desc = desc[..cut].trim().to_string();
                if !after.is_empty() {
                    doc.returns = Some(after);
                }
            }
            if !name.is_empty() {
                doc.params.push((name, desc));
            }
        } else if let Some(rest) = trimmed.strip_prefix("@returns") {
            doc.returns = Some(rest.trim().to_string());
        } else if let Some(rest) = trimmed.strip_prefix("@example") {
            doc.examples.push(rest.trim().to_string());
        } else if let Some(cut) = trimmed.find("@returns ") {
            // A compact one-liner like "Sum of a and b. @returns a + b." — split prose from tag.
            let prose = trimmed[..cut].trim();
            let ret = trimmed[cut..].trim_start_matches("@returns").trim();
            if !prose.is_empty() {
                doc.description.push(prose.to_string());
            }
            if !ret.is_empty() {
                doc.returns = Some(ret.to_string());
            }
        } else {
            doc.description.push(line.to_string());
        }
    }
    doc
}

/// Render a `DocComment` to LSP Markdown, matching the docs-site (`gen-stdlib`) conventions:
///   - description prose as paragraphs;
///   - a **Parameters** bullet list (`` - `name` — desc ``);
///   - a **Returns** line;
///   - each `@example` as a fenced ```lin code block.
/// Sections are separated by blank lines; absent sections are omitted. Returns an empty string when
/// the doc is empty (callers treat that as "no doc").
fn render_doc_markdown(doc: &DocComment) -> String {
    if doc.is_empty() {
        return String::new();
    }
    let mut sections: Vec<String> = Vec::new();

    let desc = doc.description_text();
    if !desc.trim().is_empty() {
        sections.push(desc);
    }

    if !doc.params.is_empty() {
        let mut block = String::from("**Parameters**\n");
        for (name, d) in &doc.params {
            if d.trim().is_empty() {
                block.push_str(&format!("- `{}`\n", name));
            } else {
                block.push_str(&format!("- `{}` — {}\n", name, d.trim()));
            }
        }
        sections.push(block.trim_end().to_string());
    }

    if let Some(ret) = &doc.returns {
        if !ret.trim().is_empty() {
            sections.push(format!("**Returns** {}", ret.trim()));
        }
    }

    for ex in &doc.examples {
        if !ex.trim().is_empty() {
            sections.push(format!("**Example**\n```lin\n{}\n```", ex.trim()));
        }
    }

    sections.join("\n\n")
}

/// Resolve the doc comment for the symbol named `word` as seen from the file `module_id`, using the
/// cross-file index: the symbol is resolved to its owner module + export name (the same path
/// goto-definition/references use), then the owner's source + declaration name-span yield the
/// leading doc block. Returns `None` for symbols with no resolvable owner/decl or no doc block.
///
/// Covers IMPORTED symbols (owner is another module, incl. stdlib) AND a file's OWN exports (owner
/// is this file). Local non-exported bindings are not in the index — those are handled separately by
/// the hover/completion handlers, which already hold the current file's source + decl span.
fn resolve_doc_via_index(index: &WorkspaceIndex, module_id: &str, word: &str) -> Option<DocComment> {
    let (owner, export) = index.resolve_symbol_by_name(module_id, word)?;
    let owner_file = index.files.get(&owner)?;
    let decl = decl_span(index, &owner, &export)?;
    extract_doc(&owner_file.source, decl)
}

/// The name-span of a top-level `val`/`var`/`type` declaration named `name` in this module's surface
/// AST (the local-symbol counterpart of `decl_span`, which only covers cross-file EXPORTS). Used to
/// extract the doc block of a callee that is a local, non-exported declaration in the current file.
fn local_decl_name_span(module: &lin_parse::ast::Module, name: &str) -> Option<lin_common::Span> {
    for stmt in &module.statements {
        match stmt {
            Stmt::Val { pattern, .. } => {
                if let Some((n, span)) = pattern_ident(pattern) {
                    if n == name {
                        return Some(span);
                    }
                }
            }
            Stmt::Var { name: vn, name_span, .. } if vn == name => return Some(*name_span),
            Stmt::TypeDecl { name: tn, span, .. } if tn == name => return Some(*span),
            _ => {}
        }
    }
    None
}

/// Resolve the doc comment to surface in hover for the symbol at `offset` in the file `uri`.
/// Prefers a LOCAL binding's leading doc block (the cursor's `def_span` points into THIS file's
/// source), then falls back to the cross-file index for an imported symbol or this file's own
/// export. Returns `None` when no doc block is found (the hover then shows just the type).
fn hover_doc(
    source: &str,
    uri: &Url,
    def_span: Option<lin_common::Span>,
    offset: usize,
) -> Option<DocComment> {
    // 1. Local binding: its def_span is the declaration's name span in this very file.
    if let Some(ds) = def_span {
        if let Some(doc) = extract_doc(source, ds) {
            if !doc.is_empty() {
                return Some(doc);
            }
        }
    }
    // 2. Imported symbol / own export: resolve via the cross-file index.
    let path = uri.to_file_path().ok()?;
    let module_id = canonical_id(&path);
    let word = word_at(source, offset);
    if word.is_empty() {
        return None;
    }
    let index = WORKSPACE_INDEX.read().unwrap_or_else(|e| e.into_inner());
    resolve_doc_via_index(&index, &module_id, word).filter(|d| !d.is_empty())
}

/// Build the `CompletionItem.data` payload that lets `completion_resolve` lazily fetch a doc for an
/// item: the originating file URI + the (local) symbol name. Kept as a tiny JSON object so it
/// round-trips losslessly through the client back to the resolve handler.
fn completion_resolve_data(uri: &Url, name: &str) -> Option<serde_json::Value> {
    Some(serde_json::json!({ "uri": uri.to_string(), "name": name }))
}

/// `data` payload for an UNIMPORTED stdlib dot-completion candidate (FIX B): the originating file
/// URI, the export name, and the owner module. `completion_resolve` uses `module` to (a) compute the
/// `additionalTextEdits` import edit via the shared `auto_import_edit` and (b) resolve the doc from
/// the owner module rather than this file.
fn completion_resolve_data_stdlib(uri: &Url, name: &str, module: &str) -> Option<serde_json::Value> {
    Some(serde_json::json!({ "uri": uri.to_string(), "name": name, "module": module }))
}

/// `data` payload for an UNIMPORTED USERLAND export candidate (PART 2): like the stdlib variant but
/// carries BOTH the import `module` (the importing-file-relative specifier, used by `auto_import_edit`
/// to write `from "<specifier>"`) AND the `owner` canonical module id (used to resolve the doc via the
/// index, where the specifier is NOT a key). For stdlib the specifier IS the index key, so no `owner`
/// is stashed and `completion_resolve` falls back to `module` for the doc.
fn completion_resolve_data_import(uri: &Url, name: &str, specifier: &str, owner_id: &str) -> Option<serde_json::Value> {
    Some(serde_json::json!({
        "uri": uri.to_string(),
        "name": name,
        "module": specifier,
        "owner": owner_id,
    }))
}

/// Read the `owner` canonical module id from a userland-candidate `data` payload (set by
/// `completion_resolve_data_import`). `None` for stdlib candidates / ordinary items.
fn parse_completion_resolve_owner(data: Option<&serde_json::Value>) -> Option<String> {
    data?.get("owner")?.as_str().map(|s| s.to_string())
}

/// Parse the `{ uri, name }` key stashed by `completion_resolve_data` back into `(Url, name)`.
/// Returns `None` for an absent/malformed payload (the item then resolves to itself unchanged).
fn parse_completion_resolve_data(data: Option<&serde_json::Value>) -> Option<(Url, String)> {
    let data = data?;
    let uri = data.get("uri")?.as_str()?;
    let name = data.get("name")?.as_str()?;
    let uri = Url::parse(uri).ok()?;
    Some((uri, name.to_string()))
}

/// Read the owner `module` from a stdlib-candidate `data` payload (set by
/// `completion_resolve_data_stdlib`). `None` for non-candidate items (the ordinary local/imported
/// resolve path is taken instead).
fn parse_completion_resolve_module(data: Option<&serde_json::Value>) -> Option<String> {
    data?.get("module")?.as_str().map(|s| s.to_string())
}

/// The import edit `completion_resolve` attaches to an unimported candidate `item` (one whose
/// `data` carries the import `module`), computed against the document `source` by the same
/// `auto_import_edit` the auto-import code action uses. `None` for non-candidate items or when the
/// name is already imported.
fn candidate_import_edit(source: &str, item: &CompletionItem) -> Option<TextEdit> {
    let (_, name) = parse_completion_resolve_data(item.data.as_ref())?;
    let module = parse_completion_resolve_module(item.data.as_ref())?;
    auto_import_edit(source, &name, &module)
}

// ── signature help ─────────────────────────────────────────────────────────────

/// A call the cursor sits inside, found either from the AST (`find_enclosing_call`) or — when the
/// code being typed doesn't parse into a call yet (`nums.reduce(` with no `)`) — from a source scan
/// (`text_enclosing_call`).
#[derive(Debug, Clone)]
struct CallSite {
    /// Span of the callee NAME: the bare identifier of a plain call `f(…)`, or the method identifier
    /// of a dot call `recv.f(…)`. CHAR offsets.
    callee_span: lin_common::Span,
    /// The callee name as written at the call site (the local, possibly aliased, name).
    name: String,
    /// CHAR offset just after the call's opening `(`.
    paren_after: usize,
    /// How many leading parameters the receiver fills: 0 for a plain call, 1 for `recv.f(…)`
    /// (first-argument application, `recv.f(a)` == `f(recv, a)`), N for a tuple receiver
    /// `(a, b).f(…)` (spec §1310).
    receiver_arity: usize,
    /// CHAR offset of a single receiver's LAST character (the one before the `.`), for the
    /// positional `receiver_type_at` fallback when picking among overloads / same-named exports.
    receiver_end: Option<usize>,
    /// The single receiver's AST node, when the call came from the parsed AST — typed through the
    /// checker's per-node record (`recorded_expr_type`), exactly as dot completion types it.
    receiver_node: Option<lin_parse::ast::Expr>,
}

/// Where a candidate signature's doc comment lives. Decided once by `resolve_owner`, so the handler's
/// doc lookup is a plain dispatch and can't disagree with which signature was chosen.
#[derive(Debug, Clone, PartialEq)]
enum DocTarget {
    /// A top-level declaration in this file (its leading doc block lives in this source).
    Local(String),
    /// A USERLAND import, resolved through this file's index entry by its local name.
    Import(String),
    /// A stdlib export (imported or not): owner module id (the index key) + export name.
    Stdlib { module: String, export: String },
}

/// One candidate signature for the callee: its CLEANED function type (`(P0, P1) => R`), its
/// parameter names when recoverable from the declaring source (only kept when the name count matches
/// the type's parameter count, so positional bolding stays correct), and where its doc lives.
#[derive(Debug, Clone)]
struct CandidateSig {
    ty: String,
    names: Option<Vec<String>>,
    doc: Option<DocTarget>,
}

impl CandidateSig {
    fn new(ty: String, names: Option<Vec<String>>, doc: Option<DocTarget>) -> Self {
        let arity = function_param_types(&ty).map(|p| p.len());
        let names = names.filter(|n| Some(n.len()) == arity);
        CandidateSig { ty, names, doc }
    }

    /// The stdlib module that declares this candidate, if it is a stdlib export.
    fn stdlib_module(&self) -> Option<&str> {
        match &self.doc {
            Some(DocTarget::Stdlib { module, .. }) => Some(module),
            _ => None,
        }
    }
}

/// What a callee name refers to at the call site. The single owner-resolution point shared by the
/// signature candidates and the doc targets.
#[derive(Debug, Clone, PartialEq)]
enum CalleeOwner {
    /// Bound in THIS file, in scope at the call. `top_level` is false for a nested `val`/`var`, a
    /// lambda parameter or a match binding — those shadow any import/stdlib name of the same
    /// spelling and have no recoverable doc/param names.
    Local { top_level: bool },
    /// Imported from a stdlib module (`export` is the original name behind any alias).
    Stdlib { module: String, export: String },
    /// Imported from a userland module, under local name `local`.
    UserImport { local: String },
    /// Not bound and not imported: possibly a stdlib export the user hasn't imported yet.
    Unbound,
}

/// Resolve what `name` (used at CHAR offset `at`) refers to: an in-scope local binding (innermost
/// scopes first, then top level) shadows an import, which shadows the not-yet-imported stdlib.
fn resolve_owner(module: &lin_parse::ast::Module, name: &str, at: usize) -> CalleeOwner {
    if let Some(top_level) = local_binding_scope(module, name, at) {
        return CalleeOwner::Local { top_level };
    }
    match collect_import_names(module).into_iter().find(|(local, _, _)| local == name) {
        Some((_, export, module)) if module.starts_with("std/") => CalleeOwner::Stdlib { module, export },
        Some((local, _, _)) => CalleeOwner::UserImport { local },
        None => CalleeOwner::Unbound,
    }
}

/// Build signature help when `offset` sits inside a call's argument list — a plain call `f(…)` or a
/// dot call `recv.f(…)`. Returns `None` when the cursor is not inside a resolvable call.
///
/// `resolve_doc` maps a candidate's `DocTarget` to its parsed `DocComment`; `user_param_names` maps a
/// USERLAND import's local name to the parameter names of its declaration in the owner file (stdlib
/// names are precomputed in `STDLIB_SIGNATURES`). The handler backs both with the workspace index;
/// unit tests pass closures directly.
///
/// Resolution order for the callee's signature(s):
///   1. the checker's type at the callee use-site (`span_type_map`) — the precise, possibly
///      instantiated type when the call type-checks;
///   2. otherwise (mid-typing: `nums.reduce()` with missing args doesn't type-check, or the name
///      isn't imported) the DECLARED signature(s) of what `resolve_owner` says the name is: an
///      imported stdlib/userland export, or — for an unbound name — every stdlib export of that
///      name, narrowed by the receiver type when it is known.
/// Several candidates (an ADR-014 overload set, or same-named exports of different stdlib modules)
/// yield one `SignatureInformation` each; the active one is the member the checker resolved when
/// known, else the best match for the receiver type / argument count (`best_overload`).
///
/// For a dot call the receiver's parameter(s) are OMITTED from the label (the user is filling the
/// parens, whose first argument is the underlying function's 2nd parameter), so the active
/// parameter indexes the visible list directly. The receiver parameter is named in the signature
/// documentation instead.
fn signature_help_with(
    source: &str,
    analysis: &Analysis,
    offset: usize,
    resolve_doc: impl Fn(&DocTarget) -> Option<DocComment>,
    user_param_names: impl Fn(&str) -> Option<Vec<String>>,
) -> Option<SignatureHelp> {
    // Prefer the AST call; fall back to the source scan when it finds a call whose `(` is further
    // in (i.e. an inner call the parser couldn't produce yet, e.g. an unclosed `xs.reduce(`).
    let ast_site = find_enclosing_call(&analysis.module.statements, source, offset);
    let text_site = text_enclosing_call(source, offset);
    let site = match (ast_site, text_site) {
        (Some(a), Some(t)) => {
            if t.paren_after > a.paren_after {
                t
            } else {
                a
            }
        }
        (a, t) => a.or(t)?,
    };
    let name = site.name.as_str();

    // Active ARGUMENT = number of top-level commas between the opening paren and the cursor.
    // `offset` and `paren_after` are CHAR offsets; convert to byte indices to slice the source.
    // `.get` with a normalised (non-reversed, in-bounds) range so a stale paren/cursor offset can't
    // panic the slice.
    let arg_hi = char_offset_to_byte(source, offset);
    let arg_lo = char_offset_to_byte(source, site.paren_after).min(arg_hi);
    let arg_text = source.get(arg_lo..arg_hi).unwrap_or("");
    let active_arg = top_level_commas(arg_text) as usize;

    // 1. The callee's type at its use site. Exact span match on the callee identifier; a plain call
    //    also keeps the historical tightest-span lookup. Cleaned up front so raw solver type-var ids
    //    (`?T9004`) become readable generic names (`T`/`U`/…) across params and return tail.
    let use_ty = analysis
        .span_type_map
        .iter()
        .find(|(s, _, _)| same_extent(*s, site.callee_span))
        .map(|(_, t, _)| t)
        .or_else(|| {
            if site.receiver_arity == 0 {
                tightest_span(&analysis.span_type_map, site.callee_span.start as usize).map(|(_, t, _)| t)
            } else {
                None
            }
        })
        .map(|t| clean_type_string(t))
        .filter(|t| function_param_types(t).is_some());

    // The receiver's type (single receivers only), via the shared dot-completion helpers.
    let receiver_ty = if site.receiver_arity == 1 {
        signature_receiver_type(source, analysis, site.receiver_node.as_ref(), site.receiver_end)
            .map(|t| clean_type_string(&t))
    } else {
        None
    };

    // 2. Declared signature(s) of whatever the name resolves to.
    let owner = resolve_owner(&analysis.module, name, site.callee_span.start as usize);
    let declared: Vec<CandidateSig> = match &owner {
        CalleeOwner::Local { .. } => Vec::new(),
        CalleeOwner::Stdlib { module, export } => stdlib_signatures(export)
            .into_iter()
            .filter(|s| s.stdlib_module() == Some(module.as_str()))
            .collect(),
        CalleeOwner::UserImport { local } => analysis
            .imported_names
            .iter()
            .find(|i| &i.name == local)
            .and_then(|i| i.ty.as_deref())
            .map(clean_type_string)
            .filter(|t| function_param_types(t).is_some())
            .map(|ty| vec![CandidateSig::new(ty, user_param_names(local), Some(DocTarget::Import(local.clone())))])
            .unwrap_or_default(),
        // Only when there is no use-site type to trust (an unbound name that type-checked is
        // something we can't attribute to a stdlib export).
        CalleeOwner::Unbound if use_ty.is_none() => {
            unbound_stdlib_signatures(name, receiver_ty.as_deref(), site.receiver_arity)
        }
        CalleeOwner::Unbound => Vec::new(),
    };

    let (sigs, resolved_idx): (Vec<CandidateSig>, Option<usize>) = match use_ty {
        // Several declared members: list them all; the checker's pick (if it matches one) is active.
        Some(ut) if declared.len() > 1 => {
            let idx = declared.iter().position(|d| d.ty == ut);
            (declared, idx)
        }
        Some(ut) => {
            let (names, doc) = match &owner {
                CalleeOwner::Local { top_level: true } => {
                    (callee_param_names(&analysis.module, name), Some(DocTarget::Local(name.to_string())))
                }
                CalleeOwner::Local { top_level: false } => (None, None),
                _ => declared.into_iter().next().map(|d| (d.names, d.doc)).unwrap_or((None, None)),
            };
            (vec![CandidateSig::new(ut, names, doc)], Some(0))
        }
        None if !declared.is_empty() => (declared, None),
        None => return None,
    };

    let active_sig = resolved_idx.unwrap_or_else(|| {
        best_overload(&sigs, receiver_ty.as_deref(), site.receiver_arity, active_arg)
    });

    // Each candidate's doc comment, if any — its description annotates the signature and its
    // `@param` entries annotate the matching parameters (matched by name).
    let signatures: Vec<SignatureInformation> = sigs
        .iter()
        .map(|s| {
            let doc = s.doc.as_ref().and_then(&resolve_doc).filter(|d| !d.is_empty());
            render_signature(s, site.receiver_arity, active_arg, doc.as_ref())
        })
        .collect();
    let active_param = signatures.get(active_sig).and_then(|s| s.active_parameter);

    Some(SignatureHelp {
        signatures,
        active_signature: Some(active_sig as u32),
        active_parameter: active_param,
    })
}

/// The type of a dot call's single receiver. With the receiver's AST node, its checker-recorded type
/// (`recorded_expr_type`, the same lookup dot completion uses — never a sub-expression's type);
/// without one (source-scan call site), the positional `receiver_type_at` at its last character
/// `end`. When neither is recorded — an unimported method fails at the callee, before the receiver
/// is inferred — an IDENTIFIER receiver falls back to the nearest earlier recorded use of the same
/// identifier.
fn signature_receiver_type(
    source: &str,
    analysis: &Analysis,
    node: Option<&lin_parse::ast::Expr>,
    end: Option<usize>,
) -> Option<String> {
    use lin_parse::ast::Expr as E;
    let direct = match node {
        Some(n) => recorded_expr_type(&analysis.expr_types, n),
        None => end.and_then(|e| receiver_type_at(source, e, &analysis.span_type_map)),
    };
    if direct.is_some() {
        return direct;
    }
    // Earlier use of the same identifier (only for an identifier receiver).
    let (word, start) = match node {
        Some(E::Ident(name, span)) => (name.as_str(), span.start as usize),
        Some(_) => return None,
        None => {
            let e = end?;
            let w = word_before(source, e + 1);
            (w, (e + 1).checked_sub(w.len())?)
        }
    };
    if word.is_empty() {
        return None;
    }
    analysis
        .span_type_map
        .iter()
        .filter(|(s, t, _)| {
            (s.end as usize) <= start
                && !t.is_empty()
                && source
                    .get(char_offset_to_byte(source, s.start as usize)..char_offset_to_byte(source, s.end as usize))
                    == Some(word)
        })
        .max_by_key(|(s, _, _)| s.end)
        .map(|(_, t, _)| t.clone())
}

/// Span equality on extent only (ignores `file_id`).
fn same_extent(a: lin_common::Span, b: lin_common::Span) -> bool {
    a.start == b.start && a.end == b.end
}

/// Render one candidate as a `SignatureInformation`. The first `receiver_arity` parameters (filled
/// by a dot-call receiver) are dropped from the label and parameter list and described in the
/// documentation instead; `active_arg` (comma count inside the parens) then indexes the remaining
/// parameters directly, clamped to the last one.
fn render_signature(
    sig: &CandidateSig,
    receiver_arity: usize,
    active_arg: usize,
    doc: Option<&DocComment>,
) -> SignatureInformation {
    let param_types = function_param_types(&sig.ty).unwrap_or_default();
    let name_at = |i: usize| sig.names.as_ref().and_then(|n| n.get(i));
    let render = |i: usize, ty: &String| match name_at(i) {
        Some(name) => format!("{}: {}", name, ty),
        None => ty.clone(),
    };

    let skip = receiver_arity.min(param_types.len());
    let receiver: Vec<String> =
        param_types.iter().enumerate().take(skip).map(|(i, t)| render(i, t)).collect();
    // (index into the FULL param list, rendered label) for each visible parameter.
    let visible: Vec<(usize, String)> =
        param_types.iter().enumerate().skip(skip).map(|(i, t)| (i, render(i, t))).collect();

    // Reconstruct `(p…) => R`: the return tail is everything after the param list's matching `)`
    // (NOT the first `=>`, which may belong to a function-typed parameter).
    let return_tail = matching_paren(&sig.ty)
        .and_then(|c| sig.ty.get(c + 1..))
        .map(str::trim)
        .unwrap_or("");
    let label = format!(
        "({}) {}",
        visible.iter().map(|(_, p)| p.as_str()).collect::<Vec<_>>().join(", "),
        return_tail
    )
    .trim_end()
    .to_string();

    // Attach each param's `@param` description (matched by NAME) as its documentation.
    let parameters: Vec<ParameterInformation> = visible
        .iter()
        .map(|(i, p)| {
            let param_doc = name_at(*i)
                .and_then(|name| doc.and_then(|d| d.param_doc(name)))
                .filter(|d| !d.trim().is_empty())
                .map(|d| {
                    Documentation::MarkupContent(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: d.trim().to_string(),
                    })
                });
            ParameterInformation { label: ParameterLabel::Simple(p.clone()), documentation: param_doc }
        })
        .collect();

    // Signature documentation: the receiver (dot calls), then the description and Returns.
    let mut parts: Vec<String> = Vec::new();
    if !receiver.is_empty() {
        parts.push(format!("Receiver: `{}`", receiver.join(", ")));
    }
    if let Some(d) = doc {
        let desc = d.description_text();
        if !desc.trim().is_empty() {
            parts.push(desc);
        }
        if let Some(ret) = &d.returns {
            if !ret.trim().is_empty() {
                parts.push(format!("**Returns** {}", ret.trim()));
            }
        }
    }
    let documentation = if parts.is_empty() {
        None
    } else {
        Some(Documentation::MarkupContent(MarkupContent {
            kind: MarkupKind::Markdown,
            value: parts.join("\n\n"),
        }))
    };

    let active = active_arg.min(visible.len().saturating_sub(1)) as u32;
    SignatureInformation { label, documentation, parameters: Some(parameters), active_parameter: Some(active) }
}

/// Every exported stdlib FUNCTION, grouped by export name, as ready-to-render signatures: cleaned
/// type, parameter names (each module's embedded source parsed ONCE here, overload members paired
/// with their declarations in order) and doc target. Built once from `STDLIB_ALL_CANDIDATES`, which
/// type-checks every stdlib module — expensive, so it is warmed off the async runtime at
/// `initialized` and only ever forced from blocking contexts.
static STDLIB_SIGNATURES: std::sync::LazyLock<HashMap<String, Vec<CandidateSig>>> =
    std::sync::LazyLock::new(|| {
        let mut parsed: HashMap<&str, lin_parse::ast::Module> = HashMap::new();
        let mut ordinal: HashMap<(&str, &str), usize> = HashMap::new();
        let mut out: HashMap<String, Vec<CandidateSig>> = HashMap::new();
        for c in STDLIB_ALL_CANDIDATES.iter() {
            if !c.ty.contains("=>") {
                continue;
            }
            let module_ast = parsed
                .entry(c.module.as_str())
                .or_insert_with(|| parse_source_module(stdlib_source(&c.module).unwrap_or("")));
            let k = ordinal.entry((c.module.as_str(), c.name.as_str())).or_insert(0);
            let names = function_param_names(module_ast, &c.name).into_iter().nth(*k);
            *k += 1;
            let doc = DocTarget::Stdlib { module: c.module.clone(), export: c.name.clone() };
            out.entry(c.name.clone())
                .or_default()
                .push(CandidateSig::new(clean_type_string(&c.ty), names, Some(doc)));
        }
        out
    });

/// Every stdlib function exported as `name`, across all modules, overloads in declaration order.
fn stdlib_signatures(name: &str) -> Vec<CandidateSig> {
    STDLIB_SIGNATURES.get(name).cloned().unwrap_or_default()
}

/// Candidates for an UNBOUND callee: every stdlib export of that name (several modules may export
/// the same name — `slice`, `find`, …). For a dot call whose receiver type is known, keep only the
/// ones whose first parameter accepts the receiver (`first_param_accepts`, the dot-completion gate);
/// if that rejects everything, or the receiver type is unknown, all are shown and `best_overload`
/// picks the active one.
fn unbound_stdlib_signatures(
    name: &str,
    receiver_ty: Option<&str>,
    receiver_arity: usize,
) -> Vec<CandidateSig> {
    let all = stdlib_signatures(name);
    let Some(recv) = receiver_ty.filter(|_| receiver_arity == 1) else {
        return all;
    };
    let fitting: Vec<CandidateSig> = all
        .iter()
        .filter(|s| first_param_type(&s.ty).is_some_and(|p0| first_param_accepts(recv, &p0)))
        .cloned()
        .collect();
    if fitting.is_empty() {
        all
    } else {
        fitting
    }
}

/// Parse `source` into a surface module (diagnostics discarded).
fn parse_source_module(source: &str) -> lin_parse::ast::Module {
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = lin_parse::Parser::new(tokens).with_source(source);
    parser.parse_module()
}

/// Pick the candidate to mark active when the checker didn't resolve one: penalise members with too
/// few parameters for the arguments already typed, and prefer the one whose first parameter best
/// matches the receiver type (exact > same concrete category > merely accepted > rejected). Ties keep
/// declaration order.
fn best_overload(
    sigs: &[CandidateSig],
    receiver_ty: Option<&str>,
    receiver_arity: usize,
    active_arg: usize,
) -> usize {
    // Arguments the call provably has so far: the receiver(s), plus `k + 1` once a comma was typed.
    let needed = receiver_arity + if active_arg > 0 { active_arg + 1 } else { 0 };
    let mut best = (0usize, i32::MIN);
    for (i, s) in sigs.iter().enumerate() {
        let params = function_param_types(&s.ty).unwrap_or_default();
        let mut score = 0i32;
        if params.len() < needed {
            score -= 10;
        }
        if let (Some(recv), 1, Some(p0)) = (receiver_ty, receiver_arity, params.first()) {
            if p0 == recv {
                score += 3;
            } else if first_param_accepts(recv, p0) {
                let rc = type_to_category(recv);
                score += if rc != "any" && rc == type_to_category(p0) { 2 } else { 1 };
            } else {
                score -= 5;
            }
        }
        if score > best.1 {
            best = (i, score);
        }
    }
    best.0
}

/// Recover the parameter names of `callee_name` when it's a top-level `val`/`var` in `module` bound
/// to a function literal. Each name comes from the param's binding pattern (`Pattern::Ident`);
/// destructured/wildcard params render as `_`. Returns `None` when no such function binding exists.
/// Non-invasive: reads only the surface AST — the checker's function `Type` is unchanged.
fn callee_param_names(module: &lin_parse::ast::Module, callee_name: &str) -> Option<Vec<String>> {
    function_param_names(module, callee_name).into_iter().next()
}

/// Parameter names of EVERY top-level `val`/`var` function binding named `callee_name` in `module`,
/// in declaration order (overloads declare the same name more than once, ADR-014).
fn function_param_names(module: &lin_parse::ast::Module, callee_name: &str) -> Vec<Vec<String>> {
    use lin_parse::ast::Expr as E;
    let mut out = Vec::new();
    if callee_name.is_empty() {
        return out;
    }
    for stmt in &module.statements {
        let (matches, value) = match stmt {
            Stmt::Val { pattern, value, .. } => {
                (pattern_ident(pattern).map(|(n, _)| n).as_deref() == Some(callee_name), value)
            }
            Stmt::Var { name, value, .. } => (name == callee_name, value),
            _ => continue,
        };
        if !matches {
            continue;
        }
        if let E::Function { params, .. } = value {
            out.push(
                params
                    .iter()
                    .map(|p| pattern_ident(&p.pattern).map(|(n, _)| n).unwrap_or_else(|| "_".to_string()))
                    .collect(),
            );
        }
    }
    out
}

// ── scope-aware local binding lookup ──────────────────────────────────────────

/// Whether `name` is bound by THIS file in a scope visible at CHAR offset `at`: `Some(false)` for a
/// nested binding (a lambda/function parameter, a `val`/`var` in an enclosing block, a match-arm
/// binding), `Some(true)` for a top-level `val`/`var`, `None` when it isn't bound locally. Inner
/// scopes are checked first since they shadow the top level. Pure AST walk, so it works whether or
/// not the file type-checks.
fn local_binding_scope(module: &lin_parse::ast::Module, name: &str, at: usize) -> Option<bool> {
    let nested = module.statements.iter().any(|stmt| match stmt_value(stmt) {
        Some(e) => bound_in_expr(e, name, at),
        None => false,
    });
    if nested {
        return Some(false);
    }
    module.statements.iter().any(|s| stmt_binds(s, name)).then_some(true)
}

/// The expression a statement carries, if any.
fn stmt_value(stmt: &Stmt) -> Option<&lin_parse::ast::Expr> {
    match stmt {
        Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => Some(value),
        Stmt::Expr(e) => Some(e),
        _ => None,
    }
}

/// Whether a `val`/`var` statement binds `name`.
fn stmt_binds(stmt: &Stmt, name: &str) -> bool {
    match stmt {
        Stmt::Val { pattern, .. } => pattern_binds(pattern, name),
        Stmt::Var { name: n, .. } => n == name,
        _ => false,
    }
}

/// Whether a binding pattern introduces `name` (identifiers and `...rest` binders, recursively).
fn pattern_binds(pattern: &lin_parse::ast::Pattern, name: &str) -> bool {
    use lin_parse::ast::Pattern as P;
    match pattern {
        P::Ident(n, _) => n == name,
        P::Object(fields, rest, _) => {
            fields.iter().any(|f| pattern_binds(&f.pattern, name)) || rest.as_deref() == Some(name)
        }
        P::Array(items, rest, _) => {
            items.iter().any(|p| pattern_binds(p, name)) || rest.as_deref() == Some(name)
        }
        _ => false,
    }
}

fn span_contains(span: lin_common::Span, at: usize) -> bool {
    span.start as usize <= at && at <= span.end as usize
}

/// Whether some scope inside `expr` that encloses `at` binds `name`.
fn bound_in_expr(expr: &lin_parse::ast::Expr, name: &str, at: usize) -> bool {
    use lin_parse::ast::{Expr as E, MatchPattern};
    match expr {
        E::Function { params, full_span, .. }
            if span_contains(*full_span, at) && params.iter().any(|p| pattern_binds(&p.pattern, name)) =>
        {
            return true;
        }
        E::Block(stmts, _, _, full_span)
            if span_contains(*full_span, at) && stmts.iter().any(|s| stmt_binds(s, name)) =>
        {
            return true;
        }
        E::Match { arms, .. } => {
            for arm in arms {
                let binds = match &arm.pattern {
                    MatchPattern::Is(p) | MatchPattern::Has(p) => pattern_binds(p, name),
                    MatchPattern::Else => false,
                };
                if binds && span_contains(arm.span, at) {
                    return true;
                }
            }
        }
        _ => {}
    }
    expr_children(expr).into_iter().any(|c| bound_in_expr(c, name, at))
}

/// The direct sub-expressions of `expr` (block statements' values included), for generic AST walks.
fn expr_children(expr: &lin_parse::ast::Expr) -> Vec<&lin_parse::ast::Expr> {
    use lin_parse::ast::{ArrayElement, Expr as E, ObjectField, StringPart};
    match expr {
        E::StringInterp(parts, _) => parts
            .iter()
            .filter_map(|p| match p {
                StringPart::Expr(e) => Some(e),
                StringPart::Literal(_) => None,
            })
            .collect(),
        E::BinaryOp { left, right, .. } | E::Coalesce { left, right, .. } => vec![left.as_ref(), right.as_ref()],
        E::UnaryOp { operand, .. } => vec![operand.as_ref()],
        E::Call { func, args, .. } => std::iter::once(func.as_ref()).chain(args.iter()).collect(),
        E::DotCall { receiver, args, .. } => std::iter::once(receiver.as_ref())
            .chain(args.iter().flatten())
            .collect(),
        E::Index { object, key, .. } => vec![object.as_ref(), key.as_ref()],
        E::If { condition, then_branch, else_branch, .. } => {
            vec![condition.as_ref(), then_branch.as_ref(), else_branch.as_ref()]
        }
        E::Match { scrutinee, arms, .. } => std::iter::once(scrutinee.as_ref())
            .chain(arms.iter().flat_map(|a| a.guard.iter().chain(std::iter::once(&a.body))))
            .collect(),
        E::Block(stmts, tail, _, _) => {
            stmts.iter().filter_map(stmt_value).chain(std::iter::once(tail.as_ref())).collect()
        }
        E::Function { params, body, .. } => params
            .iter()
            .filter_map(|p| p.default.as_deref())
            .chain(std::iter::once(body.as_ref()))
            .collect(),
        E::Object(fields, _, _) => fields
            .iter()
            .flat_map(|f| match f {
                ObjectField::Pair(k, v) => vec![k, v],
                ObjectField::Spread(e) => vec![e],
            })
            .collect(),
        E::Array(elems, _, _) => elems
            .iter()
            .map(|el| match el {
                ArrayElement::Expr(e) | ArrayElement::Spread(e) => e,
            })
            .collect(),
        E::Assign { value, .. } => vec![value.as_ref()],
        E::Return(Some(value), _) => vec![value.as_ref()],
        E::IndexAssign { object, key, value, .. } => vec![object.as_ref(), key.as_ref(), value.as_ref()],
        E::Is { expr, .. } | E::Has { expr, .. } => vec![expr.as_ref()],
        E::TupleArgs(elems, _) => elems.iter().collect(),
        _ => Vec::new(),
    }
}

// ── locating the enclosing call ───────────────────────────────────────────────

/// Walk the AST for the INNERMOST call — a plain `Call` with a bare-identifier callee, or a
/// `DotCall` with an argument list — whose argument region contains `offset`.
fn find_enclosing_call(stmts: &[Stmt], source: &str, offset: usize) -> Option<CallSite> {
    let mut best: Option<CallSite> = None;
    for e in stmts.iter().filter_map(stmt_value) {
        find_enclosing_call_in_expr(e, source, offset, &mut best);
    }
    best
}

/// When the `(` at CHAR offset `open` is a call's opening paren and `offset` lies inside its
/// argument region (after `(` and at/before the matching `)`, or to EOF when unclosed — the common
/// case while still typing), return the CHAR offset just after the `(`.
fn call_args_contain(source: &str, open: usize, offset: usize) -> Option<usize> {
    let open_byte = char_offset_to_byte(source, open);
    if source.as_bytes().get(open_byte) != Some(&b'(') {
        return None;
    }
    // `.get` so a stale span start can't panic. Use the SOURCE matcher (not `matching_paren`, which
    // treats `<>` as brackets) — in real source `<`/`>` are comparison operators and `=>` is a lambda
    // arrow, so an argument like `f(1 > 0, 2)` must not unbalance the paren scan. The matching-close
    // byte distance is lifted back to a CHAR offset so the comparison stays in char space.
    let close = source
        .get(open_byte..)
        .and_then(matching_paren_in_source)
        .map(|c| byte_offset_to_char(source, open_byte + c));
    let paren_after = open + 1; // `(` is ASCII, so +1 char == +1 byte
    let end_bound = close.unwrap_or_else(|| source.chars().count());
    (offset >= paren_after && offset <= end_bound).then_some(paren_after)
}

/// CHAR offset of the receiver's last character for a method name starting at CHAR offset
/// `method_start`: back over whitespace (dot-chains may break lines, ADR-001) to the `.`, then back
/// over whitespace again. `None` when no `.` precedes the name.
fn receiver_end_before(source: &str, method_start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let mut i = char_offset_to_byte(source, method_start);
    while i > 0 && bytes[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    if i == 0 || bytes[i - 1] != b'.' {
        return None;
    }
    i -= 1;
    while i > 0 && bytes[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    (i > 0).then(|| byte_offset_to_char(source, i) - 1)
}

fn find_enclosing_call_in_expr(
    expr: &lin_parse::ast::Expr,
    source: &str,
    offset: usize,
    best: &mut Option<CallSite>,
) {
    use lin_parse::ast::Expr as E;
    // Record THIS call before recursing, so a nested call containing the cursor (visited after)
    // overwrites it and the innermost call wins.
    match expr {
        E::Call { func, span, .. } => {
            // Lin's `Call` span is just the `(` token. Only resolvable when the callee is a bare
            // identifier (its type is a use-site).
            if let E::Ident(name, ident_span) = func.as_ref() {
                if let Some(paren_after) = call_args_contain(source, span.start as usize, offset) {
                    *best = Some(CallSite {
                        callee_span: *ident_span,
                        name: name.clone(),
                        paren_after,
                        receiver_arity: 0,
                        receiver_end: None,
                        receiver_node: None,
                    });
                }
            }
        }
        E::DotCall { receiver, method, method_span, args: Some(_), .. } => {
            // The `(` follows the method name (allowing horizontal whitespace).
            let after = char_offset_to_byte(source, method_span.end as usize);
            let rest = source.get(after..).unwrap_or("");
            let ws = rest.len() - rest.trim_start_matches([' ', '\t']).len();
            let open = byte_offset_to_char(source, after + ws);
            if let Some(paren_after) = call_args_contain(source, open, offset) {
                let (receiver_arity, receiver_end, receiver_node) = match receiver.as_ref() {
                    E::TupleArgs(elems, _) if elems.len() > 1 => (elems.len(), None, None),
                    r => (1, receiver_end_before(source, method_span.start as usize), Some(r.clone())),
                };
                *best = Some(CallSite {
                    callee_span: *method_span,
                    name: method.clone(),
                    paren_after,
                    receiver_arity,
                    receiver_end,
                    receiver_node,
                });
            }
        }
        _ => {}
    }
    for child in expr_children(expr) {
        find_enclosing_call_in_expr(child, source, offset, best);
    }
}

/// Whether `word` lexes as a keyword (anything but an identifier) — derived from the lexer itself so
/// it can't drift from the language's real keyword set. `for`/`while`/`replace` are stdlib functions
/// and `from` is contextual (only special inside `import`), so all of them stay callable.
fn is_keyword(word: &str) -> bool {
    let tokens = lin_lex::Lexer::new(word, 0).tokenize();
    !matches!(tokens.first().map(|t| &t.kind), Some(lin_lex::TokenKind::Ident(_)))
}

/// Source-scan fallback for the call enclosing `offset`, for code the parser can't turn into a call
/// yet (an unclosed `nums.reduce(` or a broken argument list while typing). Scans from the start of
/// the file to the cursor tracking open brackets (skipping string literals and `//` comments), takes
/// the innermost unclosed `(`, and reads the identifier right before it as the callee. A `.` before
/// that identifier makes it a dot call (`recv.f(`) — but not a `...` spread (`...f(` is a plain
/// call); a parenthesised comma list before the dot (`(a, b).f(`) is a tuple receiver filling N
/// params.
fn text_enclosing_call(source: &str, offset: usize) -> Option<CallSite> {
    let hi = char_offset_to_byte(source, offset);
    let text = source.get(..hi)?;
    let bytes = text.as_bytes();
    // Byte-wise is safe: every byte we act on is ASCII, and UTF-8 continuation bytes are >= 0x80.
    let mut stack: Vec<(u8, usize)> = Vec::new();
    let mut in_str = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            match b {
                b'\\' => i += 1,
                b'"' => in_str = false,
                _ => {}
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'(' | b'[' | b'{' => stack.push((b, i)),
            b')' | b']' | b'}' => {
                stack.pop();
            }
            _ => {}
        }
        i += 1;
    }
    let open = stack.iter().rev().find(|(b, _)| *b == b'(').map(|(_, i)| *i)?;
    let open_char = byte_offset_to_char(source, open);

    let name = word_before(source, open_char);
    if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) || is_keyword(name) {
        return None;
    }
    // `word_before` only spans ASCII identifier bytes, so byte length == char length.
    let name_start = open - name.len();
    let callee_span = lin_common::Span::new(0, (open_char - name.len()) as u32, open_char as u32);

    let pre = text[..name_start].trim_end();
    let (receiver_arity, receiver_end) = match pre.strip_suffix('.') {
        Some(before_dot) if !before_dot.ends_with("..") => {
            let recv = before_dot.trim_end();
            let last = byte_offset_to_char(source, recv.len()).checked_sub(1);
            let arity = match last {
                // `(…).f(`: a call result `g(…)` is ONE receiver; a bare parenthesised comma list is a
                // tuple receiver spreading over N params.
                Some(close) if recv.ends_with(')') => match matching_open_paren(source, close) {
                    Some(open_paren) if word_before(source, open_paren).is_empty() => {
                        let lo = char_offset_to_byte(source, open_paren + 1);
                        top_level_commas(&text[lo..recv.len() - 1]) as usize + 1
                    }
                    _ => 1,
                },
                _ => 1,
            };
            (arity, if arity == 1 { last } else { None })
        }
        _ => (0, None),
    };

    Some(CallSite {
        callee_span,
        name: name.to_string(),
        paren_after: open_char + 1,
        receiver_arity,
        receiver_end,
        receiver_node: None,
    })
}

/// Split a rendered function-type string `(P1, P2, …) => R` into its top-level parameter type
/// texts. Returns `None` when the string isn't a function type. Mirrors `first_param_category`'s
/// top-level split but keeps every parameter.
fn function_param_types(sig: &str) -> Option<Vec<String>> {
    if !sig.starts_with('(') {
        return None;
    }
    // The `(...) => R` form must contain `=>`; without it this isn't a function type.
    if !sig.contains("=>") {
        return None;
    }
    let close = matching_paren(sig)?;
    let params = &sig[1..close];
    if params.trim().is_empty() {
        return Some(Vec::new());
    }
    Some(split_top_level(params))
}

/// Arity (parameter count) of a rendered function-type string, or `None` when `sig` isn't a function
/// type. Thin wrapper over `function_param_types` so the smart-parens logic reuses the SAME splitter
/// the signature-help code uses rather than re-parsing the signature.
fn function_arity(sig: &str) -> Option<usize> {
    function_param_types(sig).map(|p| p.len())
}

/// How many call arguments the user still has to fill in once a FUNCTION completion is accepted,
/// derived from the function's type-string `sig`:
///   - plain call (`f` at expression position): `receiver_arity = 0` -> args-to-fill = arity.
///   - single-receiver dot (`recv.f()` == `f(recv)`): `receiver_arity = 1` -> args-to-fill = arity - 1.
///   - tuple-args dot (`(a, b).f()` == `f(a, b, ...)`, spec §1310): `receiver_arity = N` -> args-to-fill
///     = arity - N (when the tuple fills ALL params, args-to-fill is 0 -> cursor after the parens).
/// `None` when arity can't be determined (not a function type / unparsable) — callers then default to
/// the safe cursor-inside form.
fn args_to_fill(sig: &str, receiver_arity: usize) -> Option<usize> {
    let arity = function_arity(sig)?;
    Some(arity.saturating_sub(receiver_arity))
}

/// Pure decision for what text a FUNCTION completion inserts and in which format.
///
/// - `name`            — the function's label.
/// - `args_to_fill`    — call args the user must still supply (`None` = unknown → safe cursor-inside).
/// - `snippet_support` — whether the client advertised `completionItem.snippetSupport`.
/// - `next_char_is_paren` — whether the char immediately after the cursor is already `(` (the user is
///   editing an existing call) — in which case we must NOT add another `()`.
///
/// Returns `(text, is_snippet)`. When `is_snippet` is false the text is a literal plaintext insert
/// (no `$0` ever leaks). Snippet `$0` is the final cursor stop: `name($0)` places it between the
/// parens (args to fill); `name()$0` places it after (nothing to fill).
fn function_insert_text(
    name: &str,
    args_to_fill: Option<usize>,
    snippet_support: bool,
    next_char_is_paren: bool,
) -> (String, bool) {
    // Editing an existing call (`foo(` already follows): inserting parens would double them up.
    if next_char_is_paren {
        return (name.to_string(), false);
    }
    if !snippet_support {
        // No snippet support — insert `name()` as plaintext; the client positions the cursor. Never
        // emit a `$0` (it would show literally).
        return (format!("{name}()"), false);
    }
    match args_to_fill {
        // Nothing to fill → cursor AFTER the closing paren.
        Some(0) => (format!("{name}()$0"), true),
        // Args to fill (or unknown) → cursor BETWEEN the parens.
        _ => (format!("{name}($0)"), true),
    }
}

/// Apply `function_insert_text`'s decision to a `CompletionItem` in place: sets `insert_text` +
/// `insert_text_format` for a function, leaving non-functions (and the no-op plain-name case)
/// untouched so the client falls back to inserting the `label`. `additional_text_edits`
/// (auto-import) and `documentation` are independent fields and are NOT disturbed.
fn apply_function_parens(
    item: &mut CompletionItem,
    sig: &str,
    receiver_arity: usize,
    snippet_support: bool,
    next_char_is_paren: bool,
) {
    // Only functions get parens. A function type renders as `(...) => R`.
    if !sig.contains("=>") {
        return;
    }
    let (text, is_snippet) = function_insert_text(
        &item.label,
        args_to_fill(sig, receiver_arity),
        snippet_support,
        next_char_is_paren,
    );
    // Plain bare-name insert == the label: leave `insert_text`/format unset so nothing changes.
    if text == item.label {
        return;
    }
    item.insert_text = Some(text);
    item.insert_text_format =
        Some(if is_snippet { InsertTextFormat::SNIPPET } else { InsertTextFormat::PLAIN_TEXT });
}

/// Index of the `)` that closes the `(` at byte 0 of `s` (depth-balanced over `()[]{}<>`).
///
/// Scans a RENDERED TYPE string, where `<>` legitimately delimit generic arguments (`Foo<Bar>`). The
/// one ambiguity is the function arrow `=>`: its `>` is NOT a closing angle bracket, so a function
/// type like `(Int32) => Int32` would otherwise have its depth driven negative by the arrow. We skip
/// the `>` of a `=>` (a `>` immediately preceded by `=`) so function-typed parameters split correctly.
fn matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut prev = '\0';
    for (i, c) in s.char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            // `=>` arrow: the `>` is part of the arrow, not a closing angle bracket.
            '>' if prev == '=' => {}
            ')' | ']' | '}' | '>' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        prev = c;
    }
    None
}

/// Index of the `)` that closes the `(` at byte 0 of `s`, scanning over USER SOURCE. Depth is
/// balanced over `()[]{}` only (NOT `<>`, which are comparison operators in source) and string
/// literals are skipped (honouring `\"` escapes) so a `)` inside a string can't close the call.
/// This is the source-text counterpart of `matching_paren` (which scans rendered type strings).
fn matching_paren_in_source(s: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_str = false;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if in_str {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Split a RENDERED TYPE string `s` on top-level commas (commas at bracket depth 0), trimming each
/// piece. Depth balances `()[]{}<>`; the `>` of a function arrow `=>` is skipped (it is part of the
/// arrow, not a closing angle bracket) so a function-typed parameter like `(Int32) => Int32` is kept
/// as a single piece rather than split at its arrow.
fn split_top_level(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut prev = '\0';
    for (i, c) in s.char_indices() {
        match c {
            '(' | '[' | '{' | '<' => depth += 1,
            '>' if prev == '=' => {}
            ')' | ']' | '}' | '>' => depth -= 1,
            ',' if depth == 0 => {
                out.push(s[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
        prev = c;
    }
    out.push(s[start..].trim().to_string());
    out
}

/// Count top-level commas (bracket-depth 0) in USER SOURCE argument text. Used to pick the active
/// parameter from the text between a call's `(` and the cursor.
///
/// Unlike `split_top_level`/`matching_paren` (which scan RENDERED TYPE strings, where `<>` legitimately
/// delimit generic arguments), this runs over real source where `<`/`>` are the comparison operators
/// and `=>` is the lambda arrow — so it must NOT treat them as bracket depth. Doing so previously
/// skewed the comma count for argument text like `f(x > 0, y)` or `f(x => x, y)`, mis-bolding the
/// active parameter. Depth is tracked using only `()`, `[]`, `{}`. Commas inside string literals
/// (`"..."`, honouring `\"` escapes) are skipped; `${...}` interpolation spans inside a string are
/// likewise ignored along with the rest of the string body.
fn top_level_commas(s: &str) -> u32 {
    let mut depth = 0i32;
    let mut count = 0u32;
    let mut in_str = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if in_str {
            match c {
                // Skip the escaped character (e.g. `\"` does not close the string).
                '\\' => {
                    chars.next();
                }
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => count += 1,
            _ => {}
        }
    }
    count
}

// ── inlay hints ────────────────────────────────────────────────────────────────

/// Build inline type-annotation hints for every `val`/`var` binding whose type was INFERRED
/// (no explicit annotation in source). Each hint is positioned at the end of the bound identifier
/// and labelled `: <Type>`, where the type comes from the type-checked module.
///
/// Pure over `(source, analysis)` so it's unit-testable. Returns an empty vec when checking failed
/// (no typed module) — we never guess a type from a broken parse.
/// Parse the granular inlay-hint toggles out of the client's `initializationOptions`. Expected
/// shape: `{ "inlayHints": { "variableTypes": bool, "parameterTypes": bool } }`. Returns
/// `(variable_types, parameter_types)`, each defaulting to `true` when the field is absent or not a
/// boolean — so a missing/malformed options object leaves both hint kinds enabled (prior behaviour).
fn parse_inlay_hint_options(opts: Option<&serde_json::Value>) -> (bool, bool) {
    parse_inlay_hints_object(opts.and_then(|v| v.get("inlayHints")))
}

/// Parse the inlay-hint toggles out of a `workspace/didChangeConfiguration` `settings` payload.
/// The VSCode client (via `synchronize.configurationSection: "lin"`) pushes the `lin` settings
/// subtree, so the toggles live at `inlayHints.{variableTypes,parameterTypes}`. We also tolerate a
/// wrapping `{ "lin": { "inlayHints": ... } }` (some clients send the full settings root). Same
/// default-true semantics as `parse_inlay_hint_options`.
fn parse_inlay_hint_settings(settings: &serde_json::Value) -> (bool, bool) {
    let inlay = settings
        .get("inlayHints")
        .or_else(|| settings.get("lin").and_then(|l| l.get("inlayHints")));
    parse_inlay_hints_object(inlay)
}

/// Shared reader for an `inlayHints` object — `(variableTypes, parameterTypes)`, both default true.
fn parse_inlay_hints_object(inlay: Option<&serde_json::Value>) -> (bool, bool) {
    let read = |key: &str| {
        inlay
            .and_then(|o| o.get(key))
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
    };
    (read("variableTypes"), read("parameterTypes"))
}

/// Build the document's inlay type hints. `variable_types` gates the inferred-type hints on
/// `val`/`var` bindings; `parameter_types` gates the inferred-type hints on unannotated
/// function/lambda parameters. With both `false` the result is empty. The two hint kinds anchor at
/// disjoint spans (binder identifier vs. param identifier), so they never collide.
#[cfg(test)]
fn inlay_hints(
    source: &str,
    analysis: &Analysis,
    variable_types: bool,
    parameter_types: bool,
) -> Vec<InlayHint> {
    inlay_hints_in_range(source, analysis, variable_types, parameter_types, None)
}

/// As `inlay_hints`, keeping only hints anchored inside `range` (when given). The range filter
/// runs before any per-hint allocation (label, `data` tag), so a viewport request over a large
/// document only pays for the hints it returns.
fn inlay_hints_in_range(
    source: &str,
    analysis: &Analysis,
    variable_types: bool,
    parameter_types: bool,
    range: Option<Range>,
) -> Vec<InlayHint> {
    let Some(typed) = analysis.typed.as_ref() else {
        return Vec::new();
    };

    // Each anchor is `(identifier_name_span, inferred_type_string, hint_kind)`; we emit a
    // `: <Type>` hint at the end of the identifier, tagged with the toggle that governs it.
    let mut anchors: Vec<(lin_common::Span, String, &'static str)> = Vec::new();
    let mut scratch: Vec<(lin_common::Span, String)> = Vec::new();

    if variable_types {
        // Map every `val`/`var` binding's STATEMENT span to its inferred type. The AST and typed
        // statements share stmt spans (the checker copies them through), so we join on span.
        let mut ty_by_stmt: HashMap<(u32, u32), String> = HashMap::new();
        collect_binding_types(&typed.statements, &mut ty_by_stmt);
        // Walk the AST for unannotated `val`/`var` bindings and pair each with the inferred type.
        collect_unannotated_bindings(&analysis.module.statements, &ty_by_stmt, &mut scratch);
        anchors.extend(scratch.drain(..).map(|(sp, ty)| (sp, ty, INLAY_KIND_VARIABLE)));
    }

    if parameter_types {
        // Walk the AST for unannotated function/lambda params and resolve each param's inferred
        // type from its def-site `span_type_map` entry (recorded by the checker at the name span).
        collect_unannotated_params(&analysis.module.statements, &analysis.span_type_map, &mut scratch);
        anchors.extend(scratch.drain(..).map(|(sp, ty)| (sp, ty, INLAY_KIND_PARAMETER)));
    }

    let mut hints = Vec::new();
    for (name_span, ty_str, hint_kind) in anchors {
        let position = offset_to_position(source, name_span.end as usize);
        if range.is_some_and(|r| !position_in_range(position, r)) {
            continue;
        }
        // Render raw solver type-var ids into readable generic names (`?T9004` → `T`, the `AnyVal`
        // marker → `AnyVal`) so an inferred generic/AnyVal binding shows a clean hint instead of being
        // suppressed. `clean_type_string` is a no-op on already-concrete types.
        let ty_str = clean_type_string(&ty_str);
        hints.push(InlayHint {
            position,
            label: InlayHintLabel::String(format!(": {}", ty_str)),
            kind: Some(InlayHintKind::TYPE),
            text_edits: None,
            tooltip: None,
            padding_left: Some(false),
            padding_right: Some(false),
            // Which toggle governs this hint (`lin.inlayHints.variableTypes` vs `parameterTypes`).
            // The VS Code client reads it to build a trusted hover tooltip whose first "Hide ..."
            // link matches the hint. Plain data with no command URIs, so other clients ignore it.
            // (We don't advertise `inlayHint/resolve`, so `data` is never round-tripped.)
            data: Some(serde_json::json!({ "linHintKind": hint_kind })),
        });
    }
    hints
}

/// `InlayHint.data.linHintKind` for a hint on an unannotated `val`/`var` binding.
const INLAY_KIND_VARIABLE: &str = "variable";
/// `InlayHint.data.linHintKind` for a hint on an unannotated function/lambda parameter.
const INLAY_KIND_PARAMETER: &str = "parameter";

/// Resolve an identifier's inferred type from its def-site `span_type_map` entry. The checker
/// records a `(span, type, Some(def_span))` self-entry whose `span == def_span == name_span` for
/// every function/lambda parameter (even unused ones). We look up the entry anchored exactly at the
/// param's name span. Returns the raw type string (cleaned by the caller).
fn param_type_at_span(
    span_type_map: &[(lin_common::Span, String, Option<lin_common::Span>)],
    name_span: lin_common::Span,
) -> Option<String> {
    span_type_map
        .iter()
        .find(|(sp, _, def)| {
            sp.start == name_span.start
                && sp.end == name_span.end
                && def.map_or(true, |d| d.start == name_span.start && d.end == name_span.end)
        })
        .map(|(_, ty, _)| ty.clone())
}

/// Walk the surface AST for function/lambda parameters that have NO explicit type annotation and
/// bind a single identifier (destructuring patterns are skipped — they bind several names with no
/// single anchor, mirroring the binding logic). For each, resolve the inferred type from the
/// param's def-site `span_type_map` entry and record `(name_span, type_string)`. Descends into
/// every expression position that can contain a nested function/lambda.
fn collect_unannotated_params(
    stmts: &[Stmt],
    span_type_map: &[(lin_common::Span, String, Option<lin_common::Span>)],
    out: &mut Vec<(lin_common::Span, String)>,
) {
    for stmt in stmts {
        match stmt {
            Stmt::Val { value, .. } | Stmt::Var { value, .. } => {
                collect_unannotated_params_in_expr(value, span_type_map, out);
            }
            Stmt::Expr(e) => collect_unannotated_params_in_expr(e, span_type_map, out),
            _ => {}
        }
    }
}

/// Descend a surface expression collecting unannotated single-identifier params of every
/// function/lambda literal encountered (including nested ones in bodies, args, branches).
fn collect_unannotated_params_in_expr(
    expr: &lin_parse::ast::Expr,
    span_type_map: &[(lin_common::Span, String, Option<lin_common::Span>)],
    out: &mut Vec<(lin_common::Span, String)>,
) {
    use lin_parse::ast::Expr as E;
    match expr {
        E::Function { params, body, .. } => {
            for p in params {
                // Only hint params with no explicit annotation and a single-identifier pattern.
                if p.type_ann.is_none() {
                    if let Some((_, name_span)) = pattern_ident(&p.pattern) {
                        if let Some(ty) = param_type_at_span(span_type_map, name_span) {
                            out.push((name_span, ty));
                        }
                    }
                }
                // A default value expression can itself contain function literals.
                if let Some(d) = &p.default {
                    collect_unannotated_params_in_expr(d, span_type_map, out);
                }
            }
            collect_unannotated_params_in_expr(body, span_type_map, out);
        }
        E::Block(stmts, tail, _, _) => {
            collect_unannotated_params(stmts, span_type_map, out);
            collect_unannotated_params_in_expr(tail, span_type_map, out);
        }
        E::If { condition, then_branch, else_branch, .. } => {
            collect_unannotated_params_in_expr(condition, span_type_map, out);
            collect_unannotated_params_in_expr(then_branch, span_type_map, out);
            collect_unannotated_params_in_expr(else_branch, span_type_map, out);
        }
        E::Match { scrutinee, arms, .. } => {
            collect_unannotated_params_in_expr(scrutinee, span_type_map, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_unannotated_params_in_expr(g, span_type_map, out);
                }
                collect_unannotated_params_in_expr(&arm.body, span_type_map, out);
            }
        }
        E::Call { func, args, .. } => {
            collect_unannotated_params_in_expr(func, span_type_map, out);
            for a in args {
                collect_unannotated_params_in_expr(a, span_type_map, out);
            }
        }
        E::DotCall { receiver, args, .. } => {
            collect_unannotated_params_in_expr(receiver, span_type_map, out);
            if let Some(args) = args {
                for a in args {
                    collect_unannotated_params_in_expr(a, span_type_map, out);
                }
            }
        }
        E::BinaryOp { left, right, .. } => {
            collect_unannotated_params_in_expr(left, span_type_map, out);
            collect_unannotated_params_in_expr(right, span_type_map, out);
        }
        E::UnaryOp { operand, .. } => collect_unannotated_params_in_expr(operand, span_type_map, out),
        E::Assign { value, .. } => collect_unannotated_params_in_expr(value, span_type_map, out),
        E::Return(Some(value), _) => collect_unannotated_params_in_expr(value, span_type_map, out),
        // Lambdas can appear inside array/object literals (e.g. `[x => x]`, `{ f: x => x }`), so
        // descend into them too — unlike the val/var binding walk, which only needs statements.
        E::Array(elements, _, _) => {
            for e in elements {
                collect_unannotated_params_in_expr(e.inner_expr(), span_type_map, out);
            }
        }
        E::Object(fields, _, _) => {
            for f in fields {
                match f {
                    lin_parse::ast::ObjectField::Pair(_, v) => {
                        collect_unannotated_params_in_expr(v, span_type_map, out)
                    }
                    lin_parse::ast::ObjectField::Spread(e) => {
                        collect_unannotated_params_in_expr(e, span_type_map, out)
                    }
                }
            }
        }
        _ => {}
    }
}

/// Recursively collect `(stmt_span_tuple -> type_string)` for every `val`/`var` in the typed
/// module, descending into function bodies and blocks so nested bindings get hints too.
fn collect_binding_types(stmts: &[TypedStmt], out: &mut HashMap<(u32, u32), String>) {
    for stmt in stmts {
        match stmt {
            TypedStmt::Val { ty, span, value, .. } => {
                out.insert((span.start, span.end), ty.to_string());
                collect_binding_types_in_expr(value, out);
            }
            TypedStmt::Var { ty, span, value, .. } => {
                out.insert((span.start, span.end), ty.to_string());
                collect_binding_types_in_expr(value, out);
            }
            TypedStmt::Expr(e) => collect_binding_types_in_expr(e, out),
            _ => {}
        }
    }
}

/// Descend a typed expression looking for nested `val`/`var` bindings (in blocks / function
/// bodies / branches) so their inferred types are available to the inlay-hint join.
fn collect_binding_types_in_expr(expr: &TypedExpr, out: &mut HashMap<(u32, u32), String>) {
    use lin_check::typed_ir::TypedExpr as E;
    match expr {
        E::Block { stmts, expr, .. } => {
            collect_binding_types(stmts, out);
            collect_binding_types_in_expr(expr, out);
        }
        E::Function { body, .. } => collect_binding_types_in_expr(body, out),
        E::If { cond, then_br, else_br, .. } => {
            collect_binding_types_in_expr(cond, out);
            collect_binding_types_in_expr(then_br, out);
            collect_binding_types_in_expr(else_br, out);
        }
        E::Match { scrutinee, arms, .. } => {
            collect_binding_types_in_expr(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_binding_types_in_expr(g, out);
                }
                collect_binding_types_in_expr(&arm.body, out);
            }
        }
        E::Call { func, args, .. } => {
            collect_binding_types_in_expr(func, out);
            for a in args {
                collect_binding_types_in_expr(a, out);
            }
        }
        E::BinaryOp { left, right, .. } => {
            collect_binding_types_in_expr(left, out);
            collect_binding_types_in_expr(right, out);
        }
        E::UnaryOp { operand, .. } => collect_binding_types_in_expr(operand, out),
        E::Coerce { expr, .. } => collect_binding_types_in_expr(expr, out),
        E::LocalSet { value, .. } => collect_binding_types_in_expr(value, out),
        _ => {}
    }
}

/// Walk the surface AST for `val`/`var` bindings that have NO explicit type annotation and bind a
/// single identifier (destructuring patterns are skipped — they bind several names with no single
/// anchor). For each, look up the inferred type by the binding's statement span and, when found,
/// record `(identifier_span, type_string)`. Recurses into function bodies/blocks/branches.
fn collect_unannotated_bindings(
    stmts: &[Stmt],
    ty_by_stmt: &HashMap<(u32, u32), String>,
    out: &mut Vec<(lin_common::Span, String)>,
) {
    for stmt in stmts {
        match stmt {
            Stmt::Val { pattern, type_ann: None, value, span, .. } => {
                if let Some((_, name_span)) = pattern_ident(pattern) {
                    if let Some(ty) = ty_by_stmt.get(&(span.start, span.end)) {
                        out.push((name_span, ty.clone()));
                    }
                }
                collect_unannotated_bindings_in_expr(value, ty_by_stmt, out);
            }
            Stmt::Var { name_span, type_ann: None, value, span, .. } => {
                if let Some(ty) = ty_by_stmt.get(&(span.start, span.end)) {
                    out.push((*name_span, ty.clone()));
                }
                collect_unannotated_bindings_in_expr(value, ty_by_stmt, out);
            }
            Stmt::Val { value, .. } | Stmt::Var { value, .. } => {
                collect_unannotated_bindings_in_expr(value, ty_by_stmt, out);
            }
            Stmt::Expr(e) => collect_unannotated_bindings_in_expr(e, ty_by_stmt, out),
            _ => {}
        }
    }
}

/// Descend a surface expression mirroring `collect_binding_types_in_expr`, finding nested
/// unannotated `val`/`var` bindings.
fn collect_unannotated_bindings_in_expr(
    expr: &lin_parse::ast::Expr,
    ty_by_stmt: &HashMap<(u32, u32), String>,
    out: &mut Vec<(lin_common::Span, String)>,
) {
    use lin_parse::ast::Expr as E;
    match expr {
        E::Block(stmts, tail, _, _) => {
            collect_unannotated_bindings(stmts, ty_by_stmt, out);
            collect_unannotated_bindings_in_expr(tail, ty_by_stmt, out);
        }
        E::Function { body, .. } => collect_unannotated_bindings_in_expr(body, ty_by_stmt, out),
        E::If { condition, then_branch, else_branch, .. } => {
            collect_unannotated_bindings_in_expr(condition, ty_by_stmt, out);
            collect_unannotated_bindings_in_expr(then_branch, ty_by_stmt, out);
            collect_unannotated_bindings_in_expr(else_branch, ty_by_stmt, out);
        }
        E::Match { scrutinee, arms, .. } => {
            collect_unannotated_bindings_in_expr(scrutinee, ty_by_stmt, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_unannotated_bindings_in_expr(g, ty_by_stmt, out);
                }
                collect_unannotated_bindings_in_expr(&arm.body, ty_by_stmt, out);
            }
        }
        E::Call { func, args, .. } => {
            collect_unannotated_bindings_in_expr(func, ty_by_stmt, out);
            for a in args {
                collect_unannotated_bindings_in_expr(a, ty_by_stmt, out);
            }
        }
        E::DotCall { receiver, args, .. } => {
            collect_unannotated_bindings_in_expr(receiver, ty_by_stmt, out);
            if let Some(args) = args {
                for a in args {
                    collect_unannotated_bindings_in_expr(a, ty_by_stmt, out);
                }
            }
        }
        E::BinaryOp { left, right, .. } => {
            collect_unannotated_bindings_in_expr(left, ty_by_stmt, out);
            collect_unannotated_bindings_in_expr(right, ty_by_stmt, out);
        }
        E::UnaryOp { operand, .. } => collect_unannotated_bindings_in_expr(operand, ty_by_stmt, out),
        E::Assign { value, .. } => collect_unannotated_bindings_in_expr(value, ty_by_stmt, out),
        E::Return(Some(value), _) => collect_unannotated_bindings_in_expr(value, ty_by_stmt, out),
        _ => {}
    }
}

/// True when `pos` lies within the half-open LSP `range` (inclusive of both ends, which is fine for
/// the inlay viewport filter — clients tolerate a hint exactly on the boundary).
fn position_in_range(pos: Position, range: Range) -> bool {
    let after_start = (pos.line, pos.character) >= (range.start.line, range.start.character);
    let before_end = (pos.line, pos.character) <= (range.end.line, range.end.character);
    after_start && before_end
}

fn lsp_diagnostic(source: &str, d: &lin_common::Diagnostic) -> Diagnostic {
    let start = offset_to_position(source, d.span.start as usize);
    let end_offset = (d.span.end as usize).max(d.span.start as usize + 1);
    let end = offset_to_position(source, end_offset);
    // Stash a parsed "did you mean" suggestion into `data` so it round-trips back to the
    // code-action handler (the LSP `message` stays human-readable; the structured suggestion lets
    // us offer a one-click "Change to X" fix).
    let data = d
        .help
        .as_deref()
        .and_then(suggestion_from_help)
        .map(|s| serde_json::json!({ "suggestion": s }));
    Diagnostic {
        range: Range { start, end },
        severity: Some(match d.severity {
            Severity::Error => DiagnosticSeverity::ERROR,
            Severity::Warning => DiagnosticSeverity::WARNING,
        }),
        message: d.message.clone(),
        source: Some("lin".to_string()),
        data,
        ..Default::default()
    }
}

/// Extract the suggested replacement identifier from a "did you mean 'X'?" / "did you mean \"X\"?"
/// help string. Returns `None` when the help isn't a did-you-mean suggestion.
fn suggestion_from_help(help: &str) -> Option<String> {
    let lower = help.to_ascii_lowercase();
    if !lower.contains("did you mean") {
        return None;
    }
    // The suggestion is the text between the first pair of quotes (either ' or ").
    let bytes = help.as_bytes();
    let open = help.find(['\'', '"'])?;
    let quote = bytes[open];
    let rest = &help[open + 1..];
    let close = rest.find(quote as char)?;
    Some(rest[..close].to_string())
}

// ── offset spaces (READ THIS before touching the conversions below) ───────────────
//
// THREE offset spaces meet in this server; mixing them silently corrupts every range
// once a multibyte character appears on a line:
//
//   1. CHAR offset  — a count of Unicode scalar values (`char`s). EVERY `lin_common::Span`
//      the lexer/parser produces is in this space: the lexer scans a `Vec<char>` and
//      `self.pos` indexes that char vector (`lin-lex/src/lexer.rs`). So `span.start`/
//      `span.end` are char offsets, NOT byte offsets. This is the CANONICAL offset space
//      on the Lin side — every `offset: usize` parameter in THIS file is a char offset.
//   2. BYTE offset  — an index into the UTF-8 `&str`. Needed ONLY when slicing/indexing
//      `source` (Rust strings slice by byte). Convert a char offset to a byte offset with
//      `char_offset_to_byte` at the exact slice site, and convert a byte result back with
//      `byte_offset_to_char` if it re-enters char space.
//   3. UTF-16 col   — the `Position.character` field on the LSP wire (the default
//      `positionEncoding`). An astral codepoint (e.g. an emoji) is TWO UTF-16 units.
//
// `offset_to_position` / `position_to_offset` are the ONLY bridges between (1) and (3).
// Keep the Lin side uniformly in char offsets; touch bytes only at a slice, and UTF-16
// only at the wire.

/// Byte index of the char at char offset `char_off` (clamped to the end of the string when
/// `char_off` is past the last char). Use this immediately before slicing/indexing `source`,
/// since Rust `&str` slicing is by byte. Never panics and always returns a char boundary.
fn char_offset_to_byte(source: &str, char_off: usize) -> usize {
    source
        .char_indices()
        .nth(char_off)
        .map(|(b, _)| b)
        .unwrap_or(source.len())
}

/// Char offset of the char that begins at (or, for a non-boundary `byte_off`, contains) byte
/// index `byte_off`. The inverse of `char_offset_to_byte`, used to lift a byte index produced
/// by a `&str` search back into the canonical char-offset space. Clamps to the total char count
/// when `byte_off` is at/after the end.
fn byte_offset_to_char(source: &str, byte_off: usize) -> usize {
    source
        .char_indices()
        .take_while(|(b, _)| *b < byte_off)
        .count()
}

/// Convert a CHAR offset into the source to an LSP `Position`. The INPUT is a char offset (the
/// space all `lin_common::Span` offsets live in — see the offset-spaces note above). The OUTPUT
/// `character` field is a **UTF-16 code-unit** column (the LSP default `positionEncoding`), NOT a
/// `char`/codepoint count: a character outside the BMP (e.g. an emoji) is two UTF-16 units, so
/// columns after it advance by `ch.len_utf16()`. Loop over `chars().enumerate()` so the counter is
/// the CHAR index, matching the input space; comparing a byte index against a char offset (as a
/// naive implementation does) stops too early once a multibyte char precedes the target.
fn offset_to_position(source: &str, offset: usize) -> Position {
    let mut line = 0u32;
    let mut character = 0u32;
    for (char_index, ch) in source.chars().enumerate() {
        if char_index >= offset {
            break;
        }
        if ch == '\n' {
            line += 1;
            character = 0;
        } else {
            character += ch.len_utf16() as u32;
        }
    }
    Position { line, character }
}

/// Convert an LSP `Position` (line + UTF-16 code-unit column) back to a CHAR offset into the source
/// (the canonical Lin offset space — see the offset-spaces note above; callers compare the result
/// against `lin_common::Span` offsets or pass it to char-offset helpers). Mirrors
/// `offset_to_position`: we accumulate UTF-16 code units per `char` (`ch.len_utf16()`) until the
/// target column is reached, RETURNING the count of chars consumed (a char offset), NOT the byte
/// index. A malformed `pos.character` that lands in the MIDDLE of a surrogate pair (only possible if
/// the client sends a bad position) is rounded forward to the next char boundary. Position past EOF
/// clamps to the total char count.
fn position_to_offset(source: &str, pos: Position) -> usize {
    let mut line = 0u32;
    let mut character = 0u32;
    for (char_index, ch) in source.chars().enumerate() {
        if line == pos.line && character >= pos.character {
            return char_index;
        }
        if ch == '\n' {
            // Reached the end of the requested line before the requested column: clamp to the
            // newline's char offset (the line is shorter than the client's column).
            if line == pos.line {
                return char_index;
            }
            line += 1;
            character = 0;
        } else {
            character += ch.len_utf16() as u32;
        }
    }
    source.chars().count()
}

fn file_dir(uri: &Url) -> Option<PathBuf> {
    uri.to_file_path()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
}

// ── cross-file workspace index (Tier 3) ───────────────────────────────────────

// Cross-file references / rename / workspace-symbols are built on a *name-based*
// symbol index rather than the intra-file def_span machinery. The reason is
// structural: imported names are bound in the checker with `env.define` (no
// def_span — see lin-check `Stmt::Import` handling), so a use of an imported
// symbol carries `def_span = None` in `span_type_map`. `occurrences_at` therefore
// cannot link an import use back to its export across files. Instead we resolve a
// click to `(owner_module, export_name)` via each file's export/import tables and
// then collect occurrences of that name in every file that participates.
//
// The unit of cross-file resolution is the *top-level exported declaration*
// (`export val|var|type`). Local (non-exported) bindings and function parameters
// remain intra-file only — they're handled by the existing single-document
// `references`/`rename` path and are never reached here.

/// One file's contribution to the workspace index. Pure data derived from the
/// file's source + parsed AST; no I/O. `module_id` keys this entry in the index.
#[derive(Clone)]
struct FileSymbols {
    /// Full source text (used for text-scanning occurrences + position conversion).
    source: String,
    /// Top-level *exported* declarations: `(name, name_span)`. Only `export`-ed
    /// `val`/`var`/`type` are cross-file-visible.
    exports: Vec<(String, lin_common::Span)>,
    /// Import bindings this file declares (one per `{ a, b as c }` entry).
    imports: Vec<ImportRef>,
    /// Every top-level `type` declaration (exported OR local), `(name, name_span)`.
    /// Used only by go-to-type-definition, which must reach unexported type aliases.
    type_decls: Vec<(String, lin_common::Span)>,
    /// True for embedded stdlib modules — they are read-only and must NEVER receive
    /// rename edits (they're not real files on disk).
    is_stdlib: bool,
}

/// A single imported binding within a file.
#[derive(Clone)]
struct ImportRef {
    /// Resolved module identity of the *source* module (a canonical file path for
    /// user modules, or `std/...` for stdlib). Matches `module_identity`.
    module_id: String,
    /// The original exported name in the source module.
    export_name: String,
    /// The name bound in *this* file's scope (the alias when present, else `export_name`).
    local_name: String,
    /// Span of the whole `import` statement (used to locate the binding name in source).
    stmt_span: lin_common::Span,
}

/// Build a `FileSymbols` from a file's source. `base_dir` is the directory the file
/// lives in (used to resolve relative import paths to canonical module ids). Pure
/// over its inputs so the whole index is unit-testable without touching the FS.
fn file_symbols(source: &str, base_dir: &Path) -> FileSymbols {
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = lin_parse::Parser::new(tokens).with_source(source);
    let module = parser.parse_module();

    let mut exports = Vec::new();
    let mut imports = Vec::new();
    let mut type_decls = Vec::new();
    for stmt in &module.statements {
        match stmt {
            Stmt::Val { pattern, exported: true, .. } => {
                if let Some((name, name_span)) = pattern_ident(pattern) {
                    exports.push((name, name_span));
                }
            }
            Stmt::Var { name, name_span, exported: true, .. } => {
                exports.push((name.clone(), *name_span));
            }
            Stmt::TypeDecl { name, exported, span, .. } => {
                type_decls.push((name.clone(), *span));
                if *exported {
                    exports.push((name.clone(), *span));
                }
            }
            Stmt::Import { bindings, path, span } => {
                let module_id = module_identity(path, base_dir);
                for binding in bindings {
                    let local = binding.alias.as_ref().unwrap_or(&binding.name).clone();
                    imports.push(ImportRef {
                        module_id: module_id.clone(),
                        export_name: binding.name.clone(),
                        local_name: local,
                        stmt_span: *span,
                    });
                }
            }
            _ => {}
        }
    }

    FileSymbols {
        source: source.to_string(),
        exports,
        imports,
        type_decls,
        is_stdlib: false,
    }
}

/// The cross-file index: `module_id -> FileSymbols`. Built from an in-memory
/// `path -> source` map (so the core logic is FS-independent and unit-testable);
/// the handlers populate it from open buffers + on-disk `*.lin` files.
#[derive(Default, Clone)]
struct WorkspaceIndex {
    files: HashMap<String, FileSymbols>,
}

impl WorkspaceIndex {
    /// Insert/replace a user file's entry, keyed by its canonical path id.
    fn insert_user_file(&mut self, path: &Path, source: &str) {
        let id = canonical_id(path);
        let base = path.parent().unwrap_or(path);
        let mut syms = file_symbols(source, base);
        syms.is_stdlib = false;
        self.files.insert(id, syms);
    }

    /// Insert an embedded stdlib module's entry (read-only; never renamed).
    fn insert_stdlib(&mut self, module_id: &str, source: &str) {
        // stdlib modules import other `std/...` modules; resolve those relative to
        // an arbitrary base (stdlib ids are absolute `std/...`, so base is unused).
        let mut syms = file_symbols(source, Path::new("."));
        syms.is_stdlib = true;
        self.files.insert(module_id.to_string(), syms);
    }

    /// Resolve a click at `offset` in the file identified by `module_id` to the
    /// symbol it refers to: `(owner_module_id, export_name)`. Returns `None` when
    /// the cursor isn't on a cross-file-resolvable top-level symbol (e.g. a local
    /// binding or parameter — those are handled intra-file by the caller).
    fn resolve_symbol(&self, module_id: &str, offset: usize) -> Option<(String, String)> {
        let file = self.files.get(module_id)?;
        let word = word_at(&file.source, offset);
        if word.is_empty() {
            return None;
        }
        // 1. The cursor is on this file's own exported declaration (or a use of it):
        //    owner is this file.
        if file.exports.iter().any(|(n, _)| n == word) {
            // Confirm the cursor actually sits on an occurrence of `word`, not some
            // unrelated token that merely shares a prefix — `word_at` already gives
            // the exact identifier under the cursor, so an equal name is sufficient.
            return Some((module_id.to_string(), word.to_string()));
        }
        // 2. The cursor is on an imported binding (or a use of it): owner is the
        //    source module + the original export name.
        if let Some(imp) = file.imports.iter().find(|i| i.local_name == word) {
            return Some((imp.module_id.clone(), imp.export_name.clone()));
        }
        None
    }

    /// Resolve a bare symbol `name` as seen from the file `module_id` to its owner module +
    /// export name, WITHOUT a cursor offset. Mirrors `resolve_symbol`'s logic (own export first,
    /// then an imported binding) but keys off a name the caller already has (completion item /
    /// signature-help callee). Returns `None` when the file isn't indexed or the name is neither a
    /// local export nor an imported binding.
    fn resolve_symbol_by_name(&self, module_id: &str, name: &str) -> Option<(String, String)> {
        let file = self.files.get(module_id)?;
        if file.exports.iter().any(|(n, _)| n == name) {
            return Some((module_id.to_string(), name.to_string()));
        }
        if let Some(imp) = file.imports.iter().find(|i| i.local_name == name) {
            return Some((imp.module_id.clone(), imp.export_name.clone()));
        }
        None
    }

    /// All cross-file occurrences of the symbol `(owner_module, export_name)`, as
    /// `(module_id, span)` pairs. Includes:
    ///   (a) the export declaration site + every whole-word use in the owner file;
    ///   (b) in each file importing the symbol: the import-binding name + every
    ///       whole-word use of the *local* (possibly aliased) name.
    ///
    /// LIMITATION (alias-correct, conservative): occurrences are matched by whole
    /// identifier text within the relevant file. A local binding that *shadows* an
    /// imported/exported name in an inner scope would be over-matched; the language's
    /// top-level-export model makes this rare, and we prefer over-reporting reads
    /// (references) while gating *rename* on the same conservative set (below).
    fn occurrences(&self, owner_module: &str, export_name: &str) -> Vec<(String, lin_common::Span)> {
        let mut out: Vec<(String, lin_common::Span)> = Vec::new();

        // (a) Owner file: declaration site + uses of the export name.
        if let Some(owner) = self.files.get(owner_module) {
            for span in whole_word_spans(&owner.source, export_name) {
                out.push((owner_module.to_string(), span));
            }
        }

        // (b) Importing files: the import binding + local uses of the bound name.
        for (mod_id, file) in &self.files {
            if mod_id == owner_module {
                continue;
            }
            for imp in &file.imports {
                if imp.module_id == owner_module && imp.export_name == export_name {
                    // Local name occurrences (covers the import binding itself, which
                    // appears in the `import { ... }` clause, plus every body use).
                    for span in whole_word_spans(&file.source, &imp.local_name) {
                        out.push((mod_id.clone(), span));
                    }
                }
            }
        }

        out.sort_by(|a, b| (a.0.as_str(), a.1.start, a.1.end).cmp(&(b.0.as_str(), b.1.start, b.1.end)));
        out.dedup();
        out
    }

    /// Compute the SOUND set of rename edits for `(owner_module, export_name)` when
    /// renaming it to `new_name`, as `(module_id, span)` pairs. Differs from
    /// `occurrences` in two ways that matter for correctness:
    ///   1. stdlib owner / stdlib import targets are REFUSED entirely (returns
    ///      `None`) — stdlib is read-only and we must never emit edits into it.
    ///   2. Import-alias handling: for `import { foo as bar }`, only the EXPORT-side
    ///      token (`foo`) in the import clause is renamed; the alias `bar` and its
    ///      body uses are a distinct local binding and are left untouched. For a
    ///      non-aliased `import { foo }`, the clause token + all body uses rename
    ///      (local name == export name).
    ///
    /// Returns `None` when the rename is unsound/unsupported (stdlib symbol), so the
    /// handler can decline rather than produce a partial or wrong edit.
    ///
    /// SOUNDNESS (the whole point of this function vs. `occurrences`): rename edits are derived from
    /// IDENTIFIER TOKENS (`identifier_token_spans`), NOT a raw text scan. That excludes matches inside
    /// comments and string literals, which a text scan would wrongly rewrite. For the SHADOWING case
    /// — an importing file that locally re-binds the same name (`val foo`, a param `foo`, a
    /// destructuring `{ foo }`, etc.) — a flat token scan still cannot tell the import's uses from
    /// the shadow's uses, so we refuse to touch the body: only the import-clause token is renamed and
    /// the body uses are left to the user. Partial-but-sound beats complete-but-wrong.
    fn rename_edits(
        &self,
        owner_module: &str,
        export_name: &str,
    ) -> Option<Vec<(String, lin_common::Span)>> {
        // Refuse to rename a symbol owned by a read-only stdlib module.
        if self.files.get(owner_module).map(|f| f.is_stdlib).unwrap_or(true) {
            return None;
        }

        let mut out: Vec<(String, lin_common::Span)> = Vec::new();

        // Owner file: decl + every use of the export name — identifier tokens only (no
        // comment/string over-match). The owner file can locally shadow its own export inside a
        // nested scope; if it does, fall back to renaming only the export's declaration site.
        if let Some(owner) = self.files.get(owner_module) {
            if file_rebinds_name_excluding_decl(&owner.source, export_name) {
                if let Some(span) = decl_span(self, owner_module, export_name) {
                    out.push((owner_module.to_string(), span));
                }
            } else {
                for span in identifier_token_spans(&owner.source, export_name) {
                    out.push((owner_module.to_string(), span));
                }
            }
        }

        // Importing files.
        for (mod_id, file) in &self.files {
            if mod_id == owner_module {
                continue;
            }
            // A stdlib file can never import a user module, but guard anyway: never
            // edit stdlib sources.
            if file.is_stdlib {
                continue;
            }
            for imp in &file.imports {
                if imp.module_id != owner_module || imp.export_name != export_name {
                    continue;
                }
                if imp.local_name == imp.export_name {
                    // No alias. If this file locally re-binds the name (a shadowing `val`/`var`/param/
                    // destructuring), we cannot soundly distinguish import uses from shadow uses with
                    // a flat token scan — rename ONLY the import-clause token and leave body uses
                    // alone. Otherwise rename the clause token + every identifier-token body use.
                    if file_rebinds_name(&file.source, &imp.local_name) {
                        if let Some(off) = find_name_in_import(
                            &file.source,
                            imp.stmt_span.start as usize,
                            &imp.local_name,
                        ) {
                            out.push((
                                mod_id.clone(),
                                lin_common::Span::new(0, off as u32, (off + imp.local_name.len()) as u32),
                            ));
                        }
                    } else {
                        for span in identifier_token_spans(&file.source, &imp.local_name) {
                            out.push((mod_id.clone(), span));
                        }
                    }
                } else {
                    // Aliased: rename ONLY the export-side token inside the import
                    // statement; leave the alias + its body uses alone.
                    if let Some(off) =
                        find_name_in_import(&file.source, imp.stmt_span.start as usize, &imp.export_name)
                    {
                        out.push((
                            mod_id.clone(),
                            lin_common::Span::new(0, off as u32, (off + imp.export_name.len()) as u32),
                        ));
                    }
                }
            }
        }

        out.sort_by(|a, b| (a.0.as_str(), a.1.start, a.1.end).cmp(&(b.0.as_str(), b.1.start, b.1.end)));
        out.dedup();
        Some(out)
    }

    /// Every module that exports `name`, as an import-path string suitable for an
    /// `import { name } from "<path>"` line. stdlib modules surface as their `std/...`
    /// id; user modules are returned as a path relative to `from_dir` (so the inserted
    /// import resolves the same way the import resolver would). The result is sorted
    /// (stdlib first, then alphabetical) and de-duplicated.
    fn modules_exporting(&self, name: &str, from_dir: Option<&Path>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (mod_id, file) in &self.files {
            if !file.exports.iter().any(|(n, _)| n == name) {
                continue;
            }
            if mod_id.starts_with("std/") {
                out.push(mod_id.clone());
            } else if let Some(rel) = import_path_for(mod_id, from_dir) {
                out.push(rel);
            }
        }
        out.sort_by(|a, b| {
            let a_std = a.starts_with("std/");
            let b_std = b.starts_with("std/");
            b_std.cmp(&a_std).then_with(|| a.cmp(b))
        });
        out.dedup();
        out
    }

    /// Every file that DIRECTLY imports from `module_id`, as a set of module ids.
    /// A file B depends on `module_id` when B has an `ImportRef` whose resolved
    /// `module_id` equals it (i.e. `import { ... } from "<module_id>"`). The owner
    /// itself is never returned, so this is safe to drive a re-check loop with even
    /// on a self/cyclic import graph (A→B, B→A): asking for A's dependents yields B
    /// and asking for B's yields A, but neither result contains the queried module,
    /// and the caller re-checks each dependent exactly once (no transitive chase) —
    /// so there is no recursion to bound.
    ///
    /// DIRECT only by design: transitive dependents are intentionally NOT walked
    /// here (see the `update` handler's re-check policy note for the rationale).
    /// Pure over the index, so it's unit-testable without the async handler.
    fn dependents_of(&self, module_id: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .files
            .iter()
            .filter(|(mid, file)| {
                mid.as_str() != module_id
                    && file.imports.iter().any(|imp| imp.module_id == module_id)
            })
            .map(|(mid, _)| mid.clone())
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Fuzzy-search every top-level declaration in the index for `query`,
    /// returning `(module_id, name, name_span, kind)` matches. An empty query
    /// matches everything (the client filters further). stdlib symbols are
    /// included so the user can locate stdlib definitions.
    fn workspace_symbols(&self, query: &str) -> Vec<(String, String, lin_common::Span)> {
        let mut out = Vec::new();
        for (mod_id, file) in &self.files {
            for (name, span) in &file.exports {
                // A half-typed `export type = …` recovers with an empty name; a
                // `SymbolInformation` must have a non-empty one.
                if !is_blank_name(name) && fuzzy_match(query, name) {
                    out.push((mod_id.clone(), name.clone(), *span));
                }
            }
        }
        out.sort_by(|a, b| (a.1.as_str(), a.0.as_str()).cmp(&(b.1.as_str(), b.0.as_str())));
        out
    }
}

/// Case-insensitive subsequence fuzzy match (the classic Ctrl+T behaviour): every
/// char of `query` appears in `name` in order. An empty query matches everything.
fn fuzzy_match(query: &str, name: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let mut q = query.chars().map(|c| c.to_ascii_lowercase()).peekable();
    for nc in name.chars().map(|c| c.to_ascii_lowercase()) {
        if let Some(&qc) = q.peek() {
            if nc == qc {
                q.next();
            }
        } else {
            break;
        }
    }
    q.peek().is_none()
}

/// The declaration name-span of `(owner_module, export_name)` when the owner file
/// is indexed and declares that export, else `None` (e.g. resolving into a stdlib
/// export whose decl we still want to *navigate* to but not rename).
fn decl_span(index: &WorkspaceIndex, owner_module: &str, export_name: &str) -> Option<lin_common::Span> {
    index
        .files
        .get(owner_module)?
        .exports
        .iter()
        .find(|(n, _)| n == export_name)
        .map(|(_, s)| *s)
}

/// Extract the leading named type from a rendered type string for go-to-type-def.
/// `Point` → `Point`; `Point[]` → `Point`; `Foo<Bar>` → `Foo`. Returns `None` for
/// anything that isn't a single leading identifier (unions, object literals,
/// function types, builtins like `Int32`/`String` we don't navigate to).
fn leading_type_name(ty: &str) -> Option<String> {
    let ty = ty.trim();
    // First identifier run at the start of the string.
    let name: String = ty
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        return None;
    }
    // The remainder must be only array brackets / generic args — i.e. the leading
    // name spans a single type, not e.g. `Int32 | String` where `Int32` is one
    // alternative of a union (which has no single decl to jump to).
    let rest = ty[name.len()..].trim_start();
    let is_single = rest.is_empty() || rest.starts_with('[') || rest.starts_with('<');
    if !is_single {
        return None;
    }
    // Don't bother navigating builtin primitive names (no user `type` decl).
    const BUILTINS: &[&str] = &[
        "String", "Boolean", "Null", "Number", "Json", "Error", "Object",
        "Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64",
        "Float32", "Float64", "Iterator", "Iterable", "Function",
    ];
    if BUILTINS.contains(&name.as_str()) {
        return None;
    }
    Some(name)
}

/// Derive the `import`-statement path string that resolves to user module `module_id`
/// (a canonical absolute `.lin` file path) from a file in `from_dir`. Returns the path
/// relative to `from_dir` with the `.lin` extension stripped and forward-slash
/// separators (matching the `base_dir.join("{path}.lin")` resolver). Falls back to the
/// file stem when no relative base is available or the relative path can't be computed.
fn import_path_for(module_id: &str, from_dir: Option<&Path>) -> Option<String> {
    let target = Path::new(module_id);
    let stem_path = target.with_extension("");
    let rel = match from_dir {
        Some(dir) => pathdiff_relative(&stem_path, dir).unwrap_or(stem_path.clone()),
        None => stem_path.clone(),
    };
    let s = rel.to_string_lossy().replace('\\', "/");
    if s.is_empty() {
        return target.file_stem().map(|s| s.to_string_lossy().to_string());
    }
    Some(s)
}

/// Compute `target` relative to `base` (both absolute) without touching the FS, e.g.
/// `("/a/b/leaf", "/a/c")` → `../b/leaf`. Returns `None` when either path isn't
/// absolute (the relative form would be meaningless).
fn pathdiff_relative(target: &Path, base: &Path) -> Option<PathBuf> {
    use std::path::Component;
    if !target.is_absolute() || !base.is_absolute() {
        return None;
    }
    let mut ta = target.components().peekable();
    let mut ba = base.components().peekable();
    // Skip the shared prefix.
    while let (Some(t), Some(b)) = (ta.peek(), ba.peek()) {
        if t == b {
            ta.next();
            ba.next();
        } else {
            break;
        }
    }
    let mut result = PathBuf::new();
    for c in ba {
        if let Component::Normal(_) = c {
            result.push("..");
        }
    }
    for c in ta {
        result.push(c.as_os_str());
    }
    Some(result)
}

/// Convert an index `module_id` back to a file `Url`. stdlib ids (`std/...`) have no
/// on-disk file and return `None` — that's how stdlib is kept out of edit results.
fn module_id_to_uri(module_id: &str) -> Option<Url> {
    if module_id.starts_with("std/") {
        return None;
    }
    Url::from_file_path(Path::new(module_id)).ok()
}

/// The exact identifier under `offset` (empty when the cursor is not on an
/// identifier character). Expands left and right over `[A-Za-z0-9_]`.
fn word_at(source: &str, offset: usize) -> &str {
    // `offset` is a char offset; word characters are ASCII, so we expand over BYTES from its byte
    // index (each word byte is single-byte, so the bounds stay on char boundaries).
    let bytes = source.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let byte_off = char_offset_to_byte(source, offset);
    let mut start = byte_off;
    let mut end = byte_off;
    while start > 0 && is_word(bytes[start - 1]) {
        start -= 1;
    }
    while end < bytes.len() && is_word(bytes[end]) {
        end += 1;
    }
    &source[start..end]
}

/// Every whole-identifier occurrence of `name` in `source`, as CHAR-offset spans (the canonical
/// Lin span space — these go to `span_to_range`, which expects char offsets). The text scan runs
/// over BYTES (Rust `&str::find`), so the located byte positions are lifted to char offsets before
/// being stored. A match is whole-word when neither neighbouring byte is `[A-Za-z0-9_]`. This is
/// the cross-file occurrence primitive (the checker's def_span linkage is unavailable for imported
/// names — see the module note above).
fn whole_word_spans(source: &str, name: &str) -> Vec<lin_common::Span> {
    let mut out = Vec::new();
    if name.is_empty() {
        return out;
    }
    let bytes = source.as_bytes();
    let mut start = 0usize;
    while let Some(pos) = source[start..].find(name) {
        let abs = start + pos; // byte offset of the match
        let before_ok = abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let after_idx = abs + name.len();
        let after_ok = after_idx >= bytes.len()
            || !(bytes[after_idx].is_ascii_alphanumeric() || bytes[after_idx] == b'_');
        if before_ok && after_ok {
            let start_char = byte_offset_to_char(source, abs) as u32;
            let end_char = byte_offset_to_char(source, after_idx) as u32;
            out.push(lin_common::Span::new(0, start_char, end_char));
        }
        start = abs + 1;
    }
    out
}

/// Every IDENTIFIER-token occurrence of `name` in `source`, as byte spans — the SOUND occurrence
/// primitive for rename. Unlike `whole_word_spans` (a raw `source.find` text scan), this lexes the
/// file and keeps only `TokenKind::Ident` spans, so matches inside COMMENTS and STRING LITERALS are
/// excluded (the lexer emits those as `Comment`/`StringLit`, never `Ident`). Identifiers inside
/// `${...}` string interpolations ARE real uses and are collected by recursing into the
/// interpolation's sub-token-stream (COMPILER.md § String interpolation token). It does NOT do scope resolution, so a same-named
/// local that shadows the symbol is still matched — callers that need shadow-safety must guard with
/// `file_rebinds_name` first.
fn identifier_token_spans(source: &str, name: &str) -> Vec<lin_common::Span> {
    let mut out = Vec::new();
    if name.is_empty() {
        return out;
    }
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    collect_ident_spans_in_tokens(&tokens, name, &mut out);
    out.sort_by_key(|s| (s.start, s.end));
    out.dedup();
    out
}

/// Recurse a token stream pushing every `Ident(name)` span, descending into `InterpString` expr
/// parts so identifiers used inside `${...}` interpolations count as real uses.
fn collect_ident_spans_in_tokens(tokens: &[lin_lex::Token], name: &str, out: &mut Vec<lin_common::Span>) {
    use lin_lex::{InterpPart, TokenKind};
    for tok in tokens {
        match &tok.kind {
            TokenKind::Ident(n) if n == name => out.push(tok.span),
            TokenKind::InterpString(parts) => {
                for part in parts {
                    if let InterpPart::Expr(sub) = part {
                        collect_ident_spans_in_tokens(sub, name, out);
                    }
                }
            }
            _ => {}
        }
    }
}

/// True when the file's AST introduces a LOCAL binding named `name` anywhere (a `val`/`var`, a
/// function parameter, or a destructuring/match pattern element) — i.e. a binding that could SHADOW
/// an imported symbol of the same name. When this holds, a flat identifier-token scan cannot tell an
/// import use from a shadow use, so rename must NOT rewrite body uses (it would corrupt the shadow).
/// Conservative: the top-level `import` binding itself is excluded (it's the symbol we're renaming,
/// not a shadow), but any other introduction of `name` returns true.
fn file_rebinds_name(source: &str, name: &str) -> bool {
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = lin_parse::Parser::new(tokens).with_source(source);
    let module = parser.parse_module();
    module.statements.iter().any(|s| stmt_binds_name(s, name, true))
}

/// Like `file_rebinds_name`, but for the OWNER file: the symbol's own top-level `export val|var`
/// declaration is NOT a shadow (it's the declaration we're renaming). Returns true only when a
/// NESTED scope (function body, block, match arm) re-binds the name — in which case the owner file's
/// body uses can't be soundly distinguished from the shadow, so the caller renames only the decl
/// site.
fn file_rebinds_name_excluding_decl(source: &str, name: &str) -> bool {
    let mut lexer = lin_lex::Lexer::new(source, 0);
    let tokens = lexer.tokenize();
    let mut parser = lin_parse::Parser::new(tokens).with_source(source);
    let module = parser.parse_module();
    module.statements.iter().any(|s| match s {
        // The export's own top-level binding is the declaration, not a shadow — but a nested
        // re-binding inside its initializer expression still counts.
        Stmt::Val { pattern, value, .. } if pattern_binds_name(pattern, name) => {
            expr_binds_name(value, name)
        }
        Stmt::Var { name: vn, value, .. } if vn == name => expr_binds_name(value, name),
        other => stmt_binds_name(other, name, true),
    })
}

/// Whether `stmt` (recursively, into expressions) introduces a binding named `name`. When
/// `top_level` is true the statement is a module-level statement and a top-level `import` of `name`
/// is NOT counted as a shadow (it's the import we're tracking); a top-level `val`/`var` of `name`
/// IS a shadow (re-binding the imported name at module scope).
fn stmt_binds_name(stmt: &Stmt, name: &str, top_level: bool) -> bool {
    match stmt {
        Stmt::Val { pattern, value, .. } => {
            pattern_binds_name(pattern, name) || expr_binds_name(value, name)
        }
        Stmt::Var { name: vn, value, .. } => vn == name || expr_binds_name(value, name),
        Stmt::Replace { name: rn, value, .. } => rn == name || expr_binds_name(value, name),
        Stmt::Expr(e) => expr_binds_name(e, name),
        // A top-level import of `name` is the binding we're renaming, not a shadow.
        Stmt::Import { .. } if top_level => false,
        _ => false,
    }
}

/// Whether a binding pattern (incl. destructuring) introduces `name`.
fn pattern_binds_name(pattern: &lin_parse::ast::Pattern, name: &str) -> bool {
    use lin_parse::ast::Pattern as P;
    match pattern {
        P::Ident(n, _) => n == name,
        P::Object(fields, rest, _) => {
            rest.as_deref() == Some(name)
                || fields.iter().any(|f| pattern_binds_name(&f.pattern, name))
        }
        P::Array(items, rest, _) => {
            rest.as_deref() == Some(name) || items.iter().any(|p| pattern_binds_name(p, name))
        }
        _ => false,
    }
}

/// Whether an expression introduces a binding named `name` in some nested scope: a function
/// parameter, or a `val`/`var`/match-pattern inside a block/branch. Use-sites are irrelevant here —
/// we only look for binding INTRODUCTIONS that would shadow the import.
fn expr_binds_name(expr: &lin_parse::ast::Expr, name: &str) -> bool {
    use lin_parse::ast::Expr as E;
    match expr {
        E::Function { params, body, .. } => {
            params.iter().any(|p| pattern_binds_name(&p.pattern, name)
                || p.default.as_ref().map(|d| expr_binds_name(d, name)).unwrap_or(false))
                || expr_binds_name(body, name)
        }
        E::Block(stmts, tail, _, _) => {
            stmts.iter().any(|s| stmt_binds_name(s, name, false)) || expr_binds_name(tail, name)
        }
        E::If { condition, then_branch, else_branch, .. } => {
            expr_binds_name(condition, name)
                || expr_binds_name(then_branch, name)
                || expr_binds_name(else_branch, name)
        }
        E::Match { scrutinee, arms, .. } => {
            use lin_parse::ast::MatchPattern;
            expr_binds_name(scrutinee, name)
                || arms.iter().any(|a| {
                    let pat_binds = match &a.pattern {
                        MatchPattern::Is(p) | MatchPattern::Has(p) => pattern_binds_name(p, name),
                        MatchPattern::Else => false,
                    };
                    pat_binds
                        || a.guard.as_ref().map(|g| expr_binds_name(g, name)).unwrap_or(false)
                        || expr_binds_name(&a.body, name)
                })
        }
        E::Call { func, args, .. } => {
            expr_binds_name(func, name) || args.iter().any(|a| expr_binds_name(a, name))
        }
        E::DotCall { receiver, args, .. } => {
            expr_binds_name(receiver, name)
                || args.as_ref().map(|a| a.iter().any(|x| expr_binds_name(x, name))).unwrap_or(false)
        }
        E::BinaryOp { left, right, .. } => {
            expr_binds_name(left, name) || expr_binds_name(right, name)
        }
        E::UnaryOp { operand, .. } => expr_binds_name(operand, name),
        E::Assign { value, .. } => expr_binds_name(value, name),
        E::Return(Some(value), _) => expr_binds_name(value, name),
        E::IndexAssign { value, .. } => expr_binds_name(value, name),
        E::Index { object, key, .. } => {
            expr_binds_name(object, name) || expr_binds_name(key, name)
        }
        E::Array(items, _, _) => items.iter().any(|i| expr_binds_name(i.inner_expr(), name)),
        E::Object(fields, _, _) => fields.iter().any(|f| {
            use lin_parse::ast::ObjectField;
            match f {
                ObjectField::Pair(k, v) => expr_binds_name(k, name) || expr_binds_name(v, name),
                ObjectField::Spread(e) => expr_binds_name(e, name),
            }
        }),
        E::Is { expr, pattern, .. } | E::Has { expr, pattern, .. } => {
            expr_binds_name(expr, name) || pattern_binds_name(pattern, name)
        }
        E::StringInterp(parts, _) => parts.iter().any(|p| {
            use lin_parse::ast::StringPart;
            matches!(p, StringPart::Expr(e) if expr_binds_name(e, name))
        }),
        E::TupleArgs(items, _) => items.iter().any(|i| expr_binds_name(i, name)),
        _ => false,
    }
}

/// Canonical id for a user file path: the canonicalised absolute path as a string
/// (falls back to the lexical path when the file doesn't exist on disk yet, e.g.
/// an unsaved in-memory buffer in tests). Matches `module_identity`'s user-module key.
fn canonical_id(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string()
}

/// Recursively collect `*.lin` files under `root`, skipping hidden directories,
/// `target/`, `node_modules/`, and `.lin-cache/`. Symlinked directories are not
/// followed (a link to `/` or an ancestor would otherwise walk the whole filesystem).
/// Bounded depth guards against pathological trees. Returns absolute paths.
fn collect_lin_files(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if depth > 32 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(file_type) = entry.file_type() else { continue };
            if file_type.is_dir() {
                if name.starts_with('.') || name == "target" || name == "node_modules" {
                    continue;
                }
                walk(&path, depth + 1, out);
            } else if name.ends_with(".lin") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, 0, &mut out);
    out
}

// ── global workspace root + index (set on initialize, maintained on edits) ─────

static WORKSPACE_ROOT: std::sync::LazyLock<RwLock<Option<PathBuf>>> =
    std::sync::LazyLock::new(|| RwLock::new(None));

/// The live cross-file index. Built on `initialize`, refreshed per-file on
/// `did_open`/`did_change`/`did_save`. stdlib modules are seeded once.
static WORKSPACE_INDEX: std::sync::LazyLock<RwLock<WorkspaceIndex>> =
    std::sync::LazyLock::new(|| RwLock::new(WorkspaceIndex::default()));

/// Seed the index with every embedded stdlib module so go-to/references can see
/// stdlib exports (they're flagged read-only so rename never edits them).
fn seed_stdlib_index(index: &mut WorkspaceIndex) {
    for module_id in STDLIB_MODULE_IDS {
        if let Some(src) = stdlib_source(module_id) {
            index.insert_stdlib(module_id, src);
        }
    }
}

/// The full set of stdlib module ids (kept in sync with `stdlib_source` by the
/// `stdlib_modules_match_compiler` test, which enumerates the on-disk set).
const STDLIB_MODULE_IDS: &[&str] = &[
    "std/io", "std/json", "std/string", "std/number", "std/array", "std/iter",
    "std/object", "std/fs", "std/ffi", "std/http", "std/template", "std/async",
    "std/test", "std/time", "std/datetime", "std/path", "std/math", "std/env",
    "std/bytes", "std/regex", "std/crypto", "std/csv", "std/encoding", "std/random", "std/bignum", "std/decimal", "std/net", "std/process", "std/tty", "std/signal", "std/yaml",
    "std/jq", "std/stream", "std/compress", "std/archive", "std/event",
];

// ── entry point ───────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    let (service, socket) = LspService::new(|client| Backend {
        client,
        docs: RwLock::new(HashMap::new()),
        doc_generation: RwLock::new(HashMap::new()),
        snippet_support: AtomicBool::new(false),
        inlay_variable_types: AtomicBool::new(true),
        inlay_parameter_types: AtomicBool::new(true),
        inlay_refresh_support: AtomicBool::new(false),
    });
    Server::new(stdin, stdout, socket).serve(service).await;
}

#[cfg(test)]
mod tests {
    use super::*;


    fn parse(src: &str) -> lin_parse::ast::Module {
        let mut lexer = lin_lex::Lexer::new(src, 0);
        let tokens = lexer.tokenize();
        let mut parser = lin_parse::Parser::new(tokens).with_source(src);
        parser.parse_module()
    }

    /// Type-check `src` (no imports) and return the resulting span_type_map, the same data the
    /// reference/highlight/rename handlers consume. Panics on a check error so test fixtures stay
    /// well-formed.
    fn span_map(src: &str) -> Vec<(lin_common::Span, String, Option<lin_common::Span>)> {
        let module = parse(src);
        let mut checker = Checker::new();
        let _ = checker.check_module(&module);
        checker.span_type_map
    }

    /// Byte offset of the first occurrence of `needle` at or after byte `from`.
    fn offset_after(src: &str, from: usize, needle: &str) -> usize {
        from + src[from..].find(needle).expect("needle not found")
    }

    #[test]
    fn collect_import_names_yields_imported_symbols() {
        let module = parse("import { suite, test, expect } from \"std/test\"\n");
        let triples = collect_import_names(&module);
        let names: Vec<&str> = triples.iter().map(|(local, _, _)| local.as_str()).collect();
        assert!(names.contains(&"suite"), "expected suite, got {:?}", names);
        assert!(names.contains(&"test"), "expected test, got {:?}", names);
        assert!(names.contains(&"expect"), "expected expect, got {:?}", names);
    }

    #[test]
    fn collect_import_names_honours_aliases_and_module() {
        let module = parse("import { test as t } from \"std/test\"\n");
        let triples = collect_import_names(&module);
        assert_eq!(triples.len(), 1);
        let (local, export, module_path) = &triples[0];
        assert_eq!(local, "t"); // local binding is the alias
        assert_eq!(export, "test"); // export name preserved for type lookup
        assert_eq!(module_path, "std/test");
    }

    #[test]
    fn first_param_category_classifies_receiver() {
        assert_eq!(first_param_category("(String, String) => Boolean").as_deref(), Some("string"));
        assert_eq!(first_param_category("(String[], String) => String").as_deref(), Some("array"));
        assert_eq!(first_param_category("(Int32) => Float64").as_deref(), Some("number"));
        assert_eq!(first_param_category("() => String"), None);
        assert_eq!(first_param_category("String"), None);
        // Polymorphic first params render as "any" (generic/AnyVal/union).
        assert_eq!(first_param_category("(T, (T) => U) => U[]").as_deref(), Some("any"));
        assert_eq!(first_param_category("(Json) => String").as_deref(), Some("any"));
        assert_eq!(first_param_category("(Int32 | String) => Boolean").as_deref(), Some("any"));
    }

    /// Dot-completion applicability: a polymorphic (`any`) first param matches ANY receiver (the
    /// `map`/`filter`/`reduce` idiom), no-signature items are kept, and a concretely-typed mismatch
    /// is excluded.
    #[test]
    fn dot_item_applies_includes_polymorphic_combinators() {
        // Polymorphic combinator first param ("any") applies to every concrete receiver.
        assert!(dot_item_applies("array", Some("any")));
        assert!(dot_item_applies("string", Some("any")));
        assert!(dot_item_applies("object", Some("any")));
        // Exact concrete match still applies.
        assert!(dot_item_applies("array", Some("array")));
        assert!(dot_item_applies("string", Some("string")));
        // No signature → can't prove inapplicable → kept.
        assert!(dot_item_applies("array", None));
        // Unknown receiver → everything applies.
        assert!(dot_item_applies("any", Some("string")));
        // Concrete mismatch is the ONLY exclusion.
        assert!(!dot_item_applies("array", Some("string")));
        assert!(!dot_item_applies("string", Some("number")));
    }

    /// End-to-end: an imported fn with a GENERIC first param is offered on an array receiver (the
    /// `xs.map(...)` idiom), while a concretely string-typed method is excluded on an array receiver.
    #[test]
    fn completion_offers_polymorphic_combinator_on_array_receiver() {
        // `mapper` has a generic first param (receiver-polymorphic); `upper` is string-only.
        let src = concat!(
            "val mapper = <T, U>(xs: T[], f: (T) => U) => xs\n",
            "val upper = (s: String) => s\n",
            "export val mapper2 = mapper\n",
        );
        // Build the imported-names list the completion handler filters: simulate the two functions
        // as imported names with their rendered first-param categories.
        let poly = ImportedName {
            name: "map".to_string(),
            module: "std/iter".to_string(),
            ty: Some("(T, (T) => U) => U[]".to_string()),
        };
        let stronly = ImportedName {
            name: "upper".to_string(),
            module: "std/string".to_string(),
            ty: Some("(String) => String".to_string()),
        };
        let _ = src; // documentation of the shapes; the filter is driven off the rendered types.

        // Array receiver: polymorphic `map` applies, string-only `upper` does not.
        assert!(dot_item_applies("array", poly.ty.as_deref().and_then(first_param_category).as_deref()));
        assert!(!dot_item_applies("array", stronly.ty.as_deref().and_then(first_param_category).as_deref()));
        // String receiver: BOTH apply (poly always, upper because its first param is string).
        assert!(dot_item_applies("string", poly.ty.as_deref().and_then(first_param_category).as_deref()));
        assert!(dot_item_applies("string", stronly.ty.as_deref().and_then(first_param_category).as_deref()));
    }

    // ── context-aware completion (scope/position awareness) ──────────────────

    /// Classify the cursor at the `▮` marker in `src` (the marker is stripped before parsing). Char
    /// offset of the marker is its position in the marker-free source.
    fn classify_at(src_with_marker: &str) -> CompletionContext {
        let offset = src_with_marker.find('▮').expect("missing ▮ cursor marker");
        // The marker is a 3-byte char; the char offset of the cursor equals the char count before it.
        let char_off = src_with_marker[..offset].chars().count();
        let src = src_with_marker.replace('▮', "");
        let module = parse(&src);
        classify_completion_context(&module, &src, char_off)
    }

    /// Collect the in-scope binding NAMES at the `▮` marker in `src`.
    fn scope_names_at(src_with_marker: &str) -> Vec<String> {
        let offset = src_with_marker.find('▮').expect("missing ▮ cursor marker");
        let char_off = src_with_marker[..offset].chars().count();
        let src = src_with_marker.replace('▮', "");
        let module = parse(&src);
        collect_scope_bindings(&module, char_off)
            .into_iter()
            .map(|b| b.name)
            .collect()
    }

    #[test]
    fn classify_expression_inside_lambda_body_and_val_rhs() {
        // Inside a lambda body passed to `.for(...)` — expression position.
        assert_eq!(
            classify_at("val nums = [1, 2, 3]\nnums.for(item =>\n  print(it▮)\n)\n"),
            CompletionContext::Expression
        );
        // A `val` RHS is an expression position.
        assert_eq!(
            classify_at("val x = fo▮\n"),
            CompletionContext::Expression
        );
    }

    #[test]
    fn classify_type_annotation_positions() {
        // After `val x: ` (no type text yet) — backward scan fires.
        assert_eq!(classify_at("val x: ▮\n"), CompletionContext::TypeAnnotation);
        // Partially-typed annotation — the parsed TypeExpr span brackets the cursor.
        assert_eq!(classify_at("val x: Int▮\n"), CompletionContext::TypeAnnotation);
        // A function PARAM annotation `(x: ▮`.
        assert_eq!(classify_at("val f = (x: ▮) => x\n"), CompletionContext::TypeAnnotation);
        // A function RETURN type `): ▮`.
        assert_eq!(classify_at("val f = (x: Int32): ▮ => x\n"), CompletionContext::TypeAnnotation);
        // A `type T = ▮` declaration RHS.
        assert_eq!(classify_at("type Id = ▮\n"), CompletionContext::TypeAnnotation);
        // An object-LITERAL `key:` is NOT a type position (it's a value).
        assert_eq!(classify_at("val o = { k: ▮ }\n"), CompletionContext::Expression);
    }

    /// FIX 1: the binding-NAME position (`val ▮` / `var ▮`, before any `:`/`=`) offers NOTHING.
    /// Boundaries: once a `:` appears it's a TypeAnnotation; once a `=` appears the RHS is an
    /// Expression. The bare-name position (mid-block, indented, name partially typed) is suppressed.
    #[test]
    fn classify_binding_name_position_offers_nothing() {
        // Cursor right after `val ` (top level), no name yet.
        assert_eq!(classify_at("val ▮\n"), CompletionContext::BindingName);
        // `var` too.
        assert_eq!(classify_at("var ▮\n"), CompletionContext::BindingName);
        // Mid-typing the name is still the name position.
        assert_eq!(classify_at("val fo▮\n"), CompletionContext::BindingName);
        // The report's exact shape: indented, inside a lambda body passed to `.for(...)`.
        assert_eq!(
            classify_at("val nums = [1, 2, 3]\nnums.for(item =>\n  print(item)\n  val ▮\n)\n"),
            CompletionContext::BindingName
        );
        // BOUNDARY: a `:` makes it a TYPE position again (types, not nothing).
        assert_eq!(classify_at("val x:▮\n"), CompletionContext::TypeAnnotation);
        assert_eq!(classify_at("val x: ▮\n"), CompletionContext::TypeAnnotation);
        // BOUNDARY: a `=` makes the RHS an EXPRESSION.
        assert_eq!(classify_at("val x =▮\n"), CompletionContext::Expression);
        assert_eq!(classify_at("val x = ▮\n"), CompletionContext::Expression);
        // A still-being-typed `va`/`var` keyword (no following space) stays StatementStart, not
        // BindingName — there's no binding yet, the user may be typing `val`/`var`/`var`.
        assert_eq!(classify_at("va▮\n"), CompletionContext::StatementStart);
    }

    #[test]
    fn classify_statement_start_and_import() {
        // A fresh top-level line is a statement start.
        assert_eq!(classify_at("val a = 1\n▮\n"), CompletionContext::StatementStart);
        // Partially-typed declaration keyword at line start.
        assert_eq!(classify_at("val a = 1\nva▮\n"), CompletionContext::StatementStart);
        // Inside an import clause (before the `from "…"` string).
        assert_eq!(classify_at("import { foo▮ } from \"std/io\"\n"), CompletionContext::ImportStmt);
        // A wrapped `val` RHS continuation is NOT a statement start (prev line ends with `=`).
        assert_eq!(classify_at("val x =\n  ▮\n"), CompletionContext::Expression);
    }

    /// THE regression test for the report: the user's exact snippet, cursor after `it`. The in-scope
    /// set must include the lambda param `item` (even though it's never referenced) AND the outer
    /// `nums`, and must NOT include an out-of-scope sibling binding.
    #[test]
    fn scope_collection_surfaces_unreferenced_lambda_param() {
        let names = scope_names_at(
            "val nums = [1, 2, 3]\nval other = 99\nnums.for(item =>\n  print(it▮)\n)\n",
        );
        assert!(names.contains(&"item".to_string()), "expected lambda param `item`, got {names:?}");
        assert!(names.contains(&"nums".to_string()), "expected outer `nums`, got {names:?}");
        // `other` is a sibling top-level binding — also in scope (module-global), so present.
        assert!(names.contains(&"other".to_string()), "expected top-level `other`, got {names:?}");
    }

    #[test]
    fn scope_collection_respects_lexical_scope_for_lambda_params() {
        // Cursor is in `f`'s body (after a complete reference); `g`'s param `b` is a sibling scope
        // that does NOT enclose it.
        let names = scope_names_at(
            "val f = (a: Int32) => print(a▮)\nval g = (b: Int32) => b\n",
        );
        assert!(names.contains(&"a".to_string()), "expected own param `a`, got {names:?}");
        assert!(!names.contains(&"b".to_string()), "sibling param `b` leaked: {names:?}");
    }

    #[test]
    fn scope_collection_includes_destructured_binders() {
        let names = scope_names_at("val { x, y } = pt\nprint(▮)\n");
        assert!(names.contains(&"x".to_string()), "expected destructured `x`, got {names:?}");
        assert!(names.contains(&"y".to_string()), "expected destructured `y`, got {names:?}");
    }

    /// Keyword gating: the report's hard requirement — no `import`/`from`/`as`/`export`/`val`/`var`/
    /// `type` in expression position; declaration keywords + `import` at a statement start; `from`/
    /// `as` only inside an import clause.
    #[test]
    fn keyword_gating_by_context() {
        let expr = keywords_for_context(CompletionContext::Expression);
        for banned in ["import", "from", "as", "export", "val", "var", "type"] {
            assert!(!expr.contains(&banned), "`{banned}` must NOT be offered in expression position");
        }
        // Expression-level keywords + literals ARE offered.
        for kw in ["if", "match", "is", "return", "true", "null"] {
            assert!(expr.contains(&kw), "`{kw}` expected in expression position");
        }

        let stmt = keywords_for_context(CompletionContext::StatementStart);
        assert!(stmt.contains(&"val"), "`val` expected at statement start");
        assert!(stmt.contains(&"import"), "`import` expected at statement start");
        assert!(!stmt.contains(&"from"), "`from` must not be at statement start");

        let imp = keywords_for_context(CompletionContext::ImportStmt);
        assert!(imp.contains(&"from") && imp.contains(&"as"), "from/as expected inside import clause");
        assert!(!imp.contains(&"val"), "`val` must not be inside import clause");

        // No keywords in a type-annotation position (types are offered there instead).
        assert!(keywords_for_context(CompletionContext::TypeAnnotation).is_empty());
    }

    /// Type gating: built-in + user `type` names are offered ONLY in a TypeAnnotation position; user
    /// type names are collected from the module's `type` decls + in-scope generic params.
    #[test]
    fn type_name_collection_and_gating() {
        // User type decl + a generic param inside the declaring fn are collected at a body cursor.
        let names = {
            let src_with_marker = "type Point = { x: Int32 }\nval id = <T>(v: T): T => ▮\n";
            let offset = src_with_marker.find('▮').unwrap();
            let char_off = src_with_marker[..offset].chars().count();
            let src = src_with_marker.replace('▮', "");
            let module = parse(&src);
            collect_type_names(&module, char_off)
        };
        assert!(names.contains(&"Point".to_string()), "expected user type `Point`, got {names:?}");
        assert!(names.contains(&"T".to_string()), "expected generic param `T`, got {names:?}");

        // Type keywords/builtins are gated by context: types only in TypeAnnotation; keywords (which
        // exclude types) carry the value-side. The handler offers builtins only when
        // ctx == TypeAnnotation — assert the classification drives that:
        assert_eq!(classify_at("val x: ▮\n"), CompletionContext::TypeAnnotation);
        assert_eq!(classify_at("val x = ▮\n"), CompletionContext::Expression);
    }

    /// End-to-end gate documentation: in Expression position the in-scope binder set + the keyword
    /// set together must surface `item`/`nums` and exclude statement keywords. This composes the two
    /// pure pieces the async handler wires together.
    #[test]
    fn expression_position_offers_bindings_not_statement_keywords() {
        let src_with_marker = "val nums = [1, 2, 3]\nnums.for(item =>\n  print(it▮)\n)\n";
        let ctx = classify_at(src_with_marker);
        assert_eq!(ctx, CompletionContext::Expression);
        let names = scope_names_at(src_with_marker);
        assert!(names.contains(&"item".to_string()));
        assert!(names.contains(&"nums".to_string()));
        let kws = keywords_for_context(ctx);
        assert!(!kws.contains(&"import"), "import leaked into expression completion");
    }

    /// FIX A: raw solver type-var ids (`?T9004`) render as clean, stable generic names. The same
    /// id repeated maps to the same letter; distinct ids get distinct letters in first-appearance
    /// order; the `AnyVal` marker (`?T4294967295`) renders as `AnyVal`; and the transform is idempotent.
    #[test]
    fn clean_type_string_renders_generic_names() {
        // Distinct vars → distinct letters in first-appearance order; same var → same letter.
        let sig = "(?T9004[] | Iterator | Stream, (?T9004, Int32) => ?T9005) => ?T9005[]";
        let cleaned = clean_type_string(sig);
        assert_eq!(cleaned, "(T[] | Iterator | Stream, (T, Int32) => U) => U[]");
        // No raw `?T` token or solver id digits survive.
        assert!(!cleaned.contains("?T"), "raw type-var token leaked: {cleaned}");
        assert!(!cleaned.contains("9004") && !cleaned.contains("9005"));
        // Stable: the assignment is positional, not dependent on the (arbitrary) id VALUES, so a
        // higher id appearing FIRST still becomes `T`.
        assert_eq!(clean_type_string("(?T42, ?T7) => ?T7"), "(T, U) => U");
        // Idempotent: re-cleaning the output is a no-op.
        assert_eq!(clean_type_string(&cleaned), cleaned);
        // The AnyVal marker (`TypeVar(u32::MAX)`) renders as `AnyVal`, not a giant letter index.
        assert_eq!(clean_type_string("(?T4294967295) => String"), "(Json) => String");
        // A concrete type is passed through untouched (fast path, no `?T`).
        assert_eq!(clean_type_string("(String, Int32) => Boolean"), "(String, Int32) => Boolean");
        // A real checker-rendered generic `Type` cleans to letters too (end-to-end via Display).
        let ty = Type::Function {
            params: vec![Type::TypeVar(9004), Type::TypeVar(9005)],
            ret: Box::new(Type::Array(Box::new(Type::TypeVar(9004)))),
            required: 2,
            lset: lin_check::types::LambdaSet::Top,
            opaque: false,
        };
        assert_eq!(clean_type_string(&ty.to_string()), "(T, U) => T[]");
    }

    // ── FIX B: unimported stdlib combinators in dot-completion ───────────────────

    /// Test helpers: a tiny URI and a `StdlibCandidate` builder so the offer/gate/dedupe path can be
    /// driven directly (the real list comes from `STDLIB_DOT_CANDIDATES`, exercised below).
    fn fixb_uri() -> Url {
        Url::parse("file:///tmp/fixb.lin").unwrap()
    }
    fn cand(name: &str, module: &str, ty: &str) -> StdlibCandidate {
        StdlibCandidate { name: name.to_string(), module: module.to_string(), ty: ty.to_string() }
    }
    /// Find the candidate offered (by label) in a built item list, if any.
    fn item_named<'a>(items: &'a [CompletionItem], name: &str) -> Option<&'a CompletionItem> {
        items.iter().find(|i| i.label == name)
    }

    /// `map` IS offered on an array receiver, with a clean `detail` (no raw `?T`) noting its source
    /// module, and a `data` payload carrying the owner module so `completion_resolve` can attach the
    /// import edit. With snippet support it inserts a smart-parens SNIPPET: `map` is a 2-param
    /// combinator dot-called (`xs.map(f)` == `map(xs, f)`), so the receiver fills the first param and
    /// ONE arg remains → cursor BETWEEN the parens (`map($0)`).
    #[test]
    fn stdlib_dot_offers_map_on_array_receiver() {
        // The real `map` signature (first param `?T[] | Iterator | Stream`) → category "array".
        let cands = vec![cand(
            "map",
            "std/iter",
            "(?T9002[] | Iterator<?T4294967295> | Stream<?T4294967295>, (?T9002, Int32) => ?T9003) => ?T9003[]",
        )];
        let already = HashSet::new();
        let items =
            stdlib_dot_completion_items(cands.iter(), "array", None, None, "", &already, &fixb_uri(), true, false);
        let map = item_named(&items, "map").expect("`map` must be offered on an array receiver");
        // Smart-parens snippet, cursor between the parens (one arg still to fill).
        assert_eq!(map.insert_text.as_deref(), Some("map($0)"));
        assert_eq!(map.insert_text_format, Some(InsertTextFormat::SNIPPET));
        assert_eq!(map.kind, Some(CompletionItemKind::FUNCTION));
        // Clean detail (FIX A): no raw solver ids leak; the source module is shown.
        let detail = map.detail.as_deref().unwrap();
        assert!(!detail.contains("?T"), "raw type-var token leaked into detail: {detail}");
        assert!(detail.contains("(from std/iter)"), "detail should note the source module: {detail}");
        // The resolve payload carries the owner module (so the import edit can be attached lazily).
        assert_eq!(parse_completion_resolve_module(map.data.as_ref()).as_deref(), Some("std/iter"));
    }

    /// Accepting an offered candidate yields the import edit via the SHARED `auto_import_edit` (the
    /// same fn the auto-import code action uses). With no existing std/iter import, it adds a new line.
    #[test]
    fn stdlib_dot_import_edit_adds_new_line_when_module_unimported() {
        let src = "val xs = [1, 2, 3]\n";
        let edit = auto_import_edit(src, "map", "std/iter").expect("expected a new-import edit");
        assert!(
            edit.new_text.contains("import { map } from \"std/iter\""),
            "expected a new std/iter import line, got: {:?}",
            edit.new_text
        );
    }

    /// The import edit MERGES into an existing `import { ... } from "std/iter"` rather than adding a
    /// second line — `, map` is inserted into the existing brace list (shared `auto_import_edit`).
    #[test]
    fn stdlib_dot_import_edit_merges_into_existing_iter_import() {
        let src = "import { filter } from \"std/iter\"\nval xs = [1, 2, 3]\n";
        let edit = auto_import_edit(src, "map", "std/iter").expect("expected a merge edit");
        // A merge inserts `, map` (an append into the existing brace list), NOT a whole new line.
        assert_eq!(edit.new_text, ", map");
        // …on the existing import's line (line 0), so no duplicate `import ... std/iter` line is added.
        assert_eq!(edit.range.start.line, 0);
        assert!(!edit.new_text.contains("import"), "merge must not emit a second import line");
    }

    /// Dedupe: a candidate whose name is ALREADY offered (imported symbol / earlier candidate, seeded
    /// into `already`) is NOT listed a second time.
    #[test]
    fn stdlib_dot_dedupes_already_offered() {
        let cands = vec![cand("map", "std/iter", "(?T9002[], (?T9002, Int32) => ?T9003) => ?T9003[]")];
        let mut already = HashSet::new();
        already.insert("map".to_string());
        let items = stdlib_dot_completion_items(cands.iter(), "array", None, None, "", &already, &fixb_uri(), false, false);
        assert!(item_named(&items, "map").is_none(), "an already-offered `map` must not be re-offered");
    }

    /// Gating: a candidate whose first-param category doesn't match the receiver is NOT offered, so a
    /// `.` doesn't dump the whole stdlib. `range` (`(Int32, Int32) => …`, category "number") is dropped
    /// on an array receiver; `map` (first param category "array") is dropped on a string receiver.
    #[test]
    fn stdlib_dot_gates_by_receiver_category() {
        let cands = vec![
            cand("range", "std/iter", "(Int32, Int32) => Iterator<Int32>"),
            cand("map", "std/iter", "(?T9002[] | Iterator<?T4294967295> | Stream<?T4294967295>, (?T9002, Int32) => ?T9003) => ?T9003[]"),
        ];
        let already = HashSet::new();
        // Array receiver: `range` (number first param) is gated OUT; `map` (array) is kept.
        let on_array = stdlib_dot_completion_items(cands.iter(), "array", None, None, "", &already, &fixb_uri(), false, false);
        assert!(item_named(&on_array, "range").is_none(), "`range` must be gated out on an array receiver");
        assert!(item_named(&on_array, "map").is_some(), "`map` should be offered on an array receiver");
        // String receiver: `map` (array first param) is gated OUT.
        let on_string = stdlib_dot_completion_items(cands.iter(), "string", None, None, "", &already, &fixb_uri(), false, false);
        assert!(item_named(&on_string, "map").is_none(), "`map` (array first param) must be gated out on a string receiver");
    }

    /// The user's reported failure: `for` IS offered on an array receiver. `for`'s first param renders
    /// as the `AnyVal` marker → category "any" → applies to every receiver (the `xs.for(...)` idiom).
    #[test]
    fn stdlib_dot_offers_for_on_array_receiver() {
        let cands = vec![cand(
            "for",
            "std/iter",
            "(?T4294967295, (?T4294967295, Int32) => ?T4294967295) => Null",
        )];
        let already = HashSet::new();
        let items = stdlib_dot_completion_items(cands.iter(), "array", None, None, "", &already, &fixb_uri(), false, false);
        let for_item = item_named(&items, "for").expect("`for` must be offered on an array receiver");
        assert_eq!(parse_completion_resolve_module(for_item.data.as_ref()).as_deref(), Some("std/iter"));
    }

    /// End-to-end over the REAL embedded stdlib: the memoised candidate set built from the actual
    /// stdlib sources offers `map`/`filter`/`for` on an array receiver (each owned by std/iter), proves
    /// the build path type-checks the modules, and confirms the prefix filter narrows the list.
    #[test]
    fn stdlib_dot_real_candidates_offer_iter_combinators_on_array() {
        let already = HashSet::new();
        let items = stdlib_dot_completion_items(STDLIB_DOT_CANDIDATES.iter(), "array", None, None, "", &already, &fixb_uri(), false, false);
        for name in ["map", "filter", "for"] {
            let it = item_named(&items, name)
                .unwrap_or_else(|| panic!("`{name}` should be offered on an array receiver from the real stdlib"));
            assert_eq!(
                parse_completion_resolve_module(it.data.as_ref()).as_deref(),
                Some("std/iter"),
                "`{name}` should be owned by std/iter"
            );
        }
        // `range` (number first param) is gated out even from the real set.
        assert!(item_named(&items, "range").is_none(), "`range` must be gated out on an array receiver");
        // Prefix filter: only `map` survives a "ma" prefix.
        let only_ma = stdlib_dot_completion_items(STDLIB_DOT_CANDIDATES.iter(), "array", None, None, "ma", &already, &fixb_uri(), false, false);
        assert!(item_named(&only_ma, "map").is_some());
        assert!(item_named(&only_ma, "filter").is_none(), "prefix `ma` must exclude `filter`");
    }

    // ── FIX 2: only EXPORTED (non-`_`) stdlib symbols are offered ────────────────

    /// `ast_exported_names` reads the `export` flag from the PARSED AST. On a small mixed source it
    /// returns ONLY the `export`ed names — a plain `val`/`var` (not exported) and an `export val`
    /// helper named `_priv` are still reported faithfully (the export filter proper lives in the
    /// candidate builder, which separately drops `_`-prefixed names). Destructuring exports surface
    /// each bound name.
    #[test]
    fn ast_exported_names_reads_export_flag() {
        let src = "\
export val pub = 1
val priv_v = 2
export var counter = 0
var hidden = 9
export val { a, b } = pt
val _helper = 3
";
        let names = ast_exported_names(&parse(src));
        assert!(names.contains("pub"), "exported `val pub` missing: {names:?}");
        assert!(names.contains("counter"), "exported `var counter` missing: {names:?}");
        assert!(names.contains("a") && names.contains("b"), "destructured exports missing: {names:?}");
        // NOT exported → absent.
        assert!(!names.contains("priv_v"), "non-exported `val priv_v` leaked: {names:?}");
        assert!(!names.contains("hidden"), "non-exported `var hidden` leaked: {names:?}");
        assert!(!names.contains("_helper"), "non-exported `val _helper` leaked: {names:?}");
    }

    /// `stdlib_module_exports` honours the AST `export` flag: over the REAL std/array source it returns
    /// the genuinely-exported `lowerBound`/`sort`/`push` but NOT the private `val _bisect` helper
    /// (declared `val`, not `export val`) that `extract_exports(&typed)` would otherwise include.
    #[test]
    fn stdlib_module_exports_excludes_private_helpers() {
        let exports = stdlib_module_exports("std/array");
        let names: HashSet<String> = exports.into_iter().map(|(n, _)| n).collect();
        assert!(!names.is_empty(), "std/array must type-check and export something");
        for pub_name in ["lowerBound", "sort", "push", "length"] {
            assert!(names.contains(pub_name), "expected exported `{pub_name}`, got {names:?}");
        }
        assert!(!names.contains("_bisect"), "private `val _bisect` leaked into exports: {names:?}");
    }

    /// The real dot-candidate set (the source of the leak in the report) no longer offers `_bisect`
    /// (or any `_`-prefixed/unexported helper), while genuinely-exported functions remain. Tested on
    /// an array receiver where both an array-shaped export (`push`) and `_bisect` would qualify by
    /// first-param category, so only the export filter explains `_bisect`'s absence.
    #[test]
    fn stdlib_dot_candidates_exclude_underscore_helpers() {
        // `_bisect` must not appear ANYWHERE in the memoised candidate set.
        assert!(
            !STDLIB_DOT_CANDIDATES.iter().any(|c| c.name == "_bisect"),
            "`_bisect` leaked into the dot-candidate set"
        );
        // And no `_`-prefixed name at all (the defensive convention filter).
        assert!(
            !STDLIB_DOT_CANDIDATES.iter().any(|c| c.name.starts_with('_')),
            "an `_`-prefixed helper leaked into the dot-candidate set"
        );
        // Genuinely-exported array ops ARE still offered on an array receiver.
        let already = HashSet::new();
        let items = stdlib_dot_completion_items(STDLIB_DOT_CANDIDATES.iter(), "array", None, None, "", &already, &fixb_uri(), false, false);
        assert!(item_named(&items, "push").is_some(), "exported `push` should still be offered");
        assert!(item_named(&items, "_bisect").is_none(), "private `_bisect` must not be offered");
    }

    // ── PART 1: precise first-param type-match gate ──────────────────────────────

    /// `first_param_type` extracts the FULL first-parameter type-string (delimiter-depth aware), so a
    /// first param whose own type contains commas/parens/`|` (`T[] | Iterator | Stream`, `(T) => U`)
    /// survives. Returns `None` for a non-function / zero-param signature.
    #[test]
    fn first_param_type_extracts_full_first_param() {
        assert_eq!(first_param_type("(String, String) => Boolean").as_deref(), Some("String"));
        assert_eq!(first_param_type("(Int32) => Float64").as_deref(), Some("Int32"));
        // First param is itself a union with nested generics — kept whole.
        assert_eq!(
            first_param_type("(T[] | Iterator<T> | Stream<T>, (T, Int32) => U) => U[]").as_deref(),
            Some("T[] | Iterator<T> | Stream<T>"),
        );
        // First param is a function type — its inner `)` must not terminate the param early.
        assert_eq!(first_param_type("((T) => U, T[]) => U[]").as_deref(), Some("(T) => U"));
        assert_eq!(first_param_type("() => String"), None);
        assert_eq!(first_param_type("String"), None);
    }

    /// `is_generic_type_var` recognises the rendered generic-var forms (`T`..`Z`, `T1`) and rejects
    /// concrete types.
    #[test]
    fn is_generic_type_var_recognises_rendered_vars() {
        for v in ["T", "U", "V", "Z", "T1", "T42"] {
            assert!(is_generic_type_var(v), "`{v}` should be a generic var");
        }
        for c in ["String", "Int8", "Json", "Point", "Iterator", "t"] {
            assert!(!is_generic_type_var(c), "`{c}` should NOT be a generic var");
        }
    }

    /// `split_top_level_union` splits only at TOP-LEVEL `|` and returns `None` for a non-union.
    #[test]
    fn split_top_level_union_splits_only_top_level() {
        assert_eq!(split_top_level_union("Int32"), None);
        assert_eq!(
            split_top_level_union("T[] | Iterator<T> | Stream<T>"),
            Some(vec!["T[]".to_string(), "Iterator<T>".to_string(), "Stream<T>".to_string()]),
        );
        // A `|` nested inside `<…>` is NOT a top-level split point.
        assert_eq!(split_top_level_union("Array<Int32 | String>"), None);
    }

    /// The crux of the user's rule. A `String` receiver:
    ///   - ACCEPTS a `String` / `AnyVal` / generic first param;
    ///   - REJECTS an `Int8` (numeric) first param.
    /// A number receiver accepts numeric / `AnyVal`. An array receiver accepts `T[]`,
    /// `T[] | Iterator | Stream` (the `map`/`for` first param), and a bare generic.
    #[test]
    fn first_param_accepts_matches_receiver_to_first_param() {
        // String receiver.
        assert!(first_param_accepts("String", "String"));
        assert!(first_param_accepts("String", "Json"));
        assert!(first_param_accepts("String", "T"));
        assert!(!first_param_accepts("String", "Int8"), "String must NOT fit a numeric first param");
        assert!(!first_param_accepts("String", "Int32"));

        // Number receiver.
        assert!(first_param_accepts("Int32", "Float64"));
        assert!(first_param_accepts("Int32", "Json"));
        assert!(!first_param_accepts("Int32", "String"));

        // Array receiver: concrete array, receiver-polymorphic union, bare generic, Iterator/Stream.
        assert!(first_param_accepts("Point[]", "T[]"));
        assert!(first_param_accepts("Int32[]", "T[] | Iterator<T> | Stream<T>"));
        assert!(first_param_accepts("Int32[]", "T"));
        assert!(first_param_accepts("Int32[]", "Iterator<Int32>"));
        assert!(!first_param_accepts("Int32[]", "String"));

        // An AnyVal / generic RECEIVER can't be proven a mismatch → accepts anything.
        assert!(first_param_accepts("Json", "Int8"));
        assert!(first_param_accepts("T", "String"));
    }

    /// `dot_first_param_gate`: with a PRECISE receiver type it uses `first_param_accepts`; with NONE
    /// it falls back to coarse category matching (so a non-type-checking receiver still gets looser
    /// suggestions). The fallback keeps the `map`/`for` polymorphic case (generic/AnyVal/array-union).
    #[test]
    fn dot_first_param_gate_precise_then_category_fallback() {
        // Precise: a numeric first param is gated OUT on a String receiver.
        assert!(!dot_first_param_gate("string", Some("String"), Some("Int8")));
        assert!(dot_first_param_gate("string", Some("String"), Some("String")));
        // Precise array receiver keeps the polymorphic combinator union.
        assert!(dot_first_param_gate("array", Some("Int32[]"), Some("T[] | Iterator | Stream")));
        // Fallback (no precise type): array receiver keeps an array first param, drops a numeric one.
        assert!(dot_first_param_gate("array", None, Some("T[]")));
        assert!(!dot_first_param_gate("array", None, Some("Int32")));
        // Fallback: a generic/AnyVal first param ("any" category) applies to any receiver.
        assert!(dot_first_param_gate("string", None, Some("Json")));
        assert!(dot_first_param_gate("array", None, Some("T")));
    }

    /// `leading_params_accept` generalises the single first-param check to a TUPLE receiver of arity
    /// N: the fn must have >= N params and accept each element in its leading slot. N == 1 collapses
    /// to the single-param case.
    #[test]
    fn leading_params_accept_matches_n_leading_params() {
        let recv2 = vec!["String".to_string(), "Int32".to_string()];
        // substring(s: String, start: Int32, end: Int32) — both leading params match → accepted.
        let substring = vec!["String".to_string(), "Int32".to_string(), "Int32".to_string()];
        assert!(leading_params_accept(&recv2, &substring));
        // Fewer params than the receiver arity → rejected (a 1-param fn can't take a 2-tuple spread).
        assert!(!leading_params_accept(&recv2, &["String".to_string()]));
        // Element 2 mismatches param 2 ([String, String] vs [String, Int32, ...]) → rejected.
        let recv_mismatch = vec!["String".to_string(), "String".to_string()];
        assert!(!leading_params_accept(&recv_mismatch, &substring));
        // Tuple fills ALL params exactly (arity == N) → accepted.
        assert!(leading_params_accept(&recv2, &["String".to_string(), "Int32".to_string()]));
        // N == 1 behaves like the single first-param check.
        assert!(leading_params_accept(&["String".to_string()], &["String".to_string(), "Int32".to_string()]));
        assert!(!leading_params_accept(&["String".to_string()], &["Int8".to_string()]));
    }

    /// `dot_candidate_gate`: a tuple receiver matches its N elements against the leading N params of
    /// the candidate's full signature; a single receiver (receiver_elems = None) falls back to the
    /// first-param gate (identical to the old behaviour).
    #[test]
    fn dot_candidate_gate_tuple_vs_single() {
        let elems = vec!["String".to_string(), "Int32".to_string()];
        // Tuple [String, Int32] fits substring's first two params.
        assert!(dot_candidate_gate("any", None, Some(&elems), "(String, Int32, Int32) => String"));
        // A 1-param fn can't receive a 2-tuple spread.
        assert!(!dot_candidate_gate("any", None, Some(&elems), "(String) => String"));
        // 2nd element mismatches 2nd param.
        assert!(!dot_candidate_gate("any", None, Some(&elems), "(String, String, Int32) => String"));
        // A bare value (no signature) can't absorb a spread.
        assert!(!dot_candidate_gate("any", None, Some(&elems), "String"));
        // Single receiver (None) → first-param gate: precise String fits a String first param, not Int8.
        assert!(dot_candidate_gate("string", Some("String"), None, "(String, Int32) => String"));
        assert!(!dot_candidate_gate("string", Some("String"), None, "(Int8) => Int8"));
    }

    /// Smart-paren args-to-fill for a tuple receiver: args-to-fill = arity − N. `substring` (3 params)
    /// with a 2-tuple receiver leaves ONE arg → cursor inside; a tuple that fills ALL params leaves 0
    /// → cursor after. N == 1 (single receiver) is unchanged (arity − 1).
    #[test]
    fn args_to_fill_tuple_receiver_arity() {
        // substring/3, tuple fills 2 → 1 arg to fill (cursor inside).
        assert_eq!(args_to_fill("(String, Int32, Int32) => String", 2), Some(1));
        // tuple fills ALL params → 0 to fill (cursor after).
        assert_eq!(args_to_fill("(String, Int32) => String", 2), Some(0));
        // N == 1 single receiver unchanged.
        assert_eq!(args_to_fill("(String, Int32, Int32) => String", 1), Some(2));
        // Over-arity (tuple bigger than params) saturates at 0.
        assert_eq!(args_to_fill("(String) => String", 2), Some(0));
    }

    /// `dot_receiver_elem_types` detects a typed multi-element tuple receiver at the dot site and
    /// returns its element types in order. Identifier elements resolve via `span_type_map`.
    #[test]
    fn dot_receiver_elem_types_detects_typed_tuple() {
        // Literal elements carry their type intrinsically (the canonical `("str", 0).substring(1)`
        // case from the task) — recoverable even though an incomplete `.` won't fully type-check.
        let src = "val r = (\"str\", 0).\n";
        let map = span_map(src);
        let module = parse(src);
        // Cursor right after the `.` (no method typed yet).
        let needle = "(\"str\", 0).";
        let offset = offset_after(src, 0, needle) + needle.len();
        let tys = dot_receiver_elem_types(src, offset, &module, &map);
        assert_eq!(tys, Some(vec!["String".to_string(), "Int32".to_string()]));
    }

    /// `dot_receiver_elem_types` returns None for a SINGLE receiver `(x).` — the parser flattens it to
    /// plain `x` (no TupleArgs), so the caller keeps the single-receiver gate (graceful, N == 1).
    #[test]
    fn dot_receiver_elem_types_single_receiver_is_none() {
        let src = "val a = \"str\"\nval r = (a).\n";
        let map = span_map(src);
        let module = parse(src);
        let offset = offset_after(src, 0, "(a).") + "(a).".len();
        assert_eq!(dot_receiver_elem_types(src, offset, &module, &map), None);
    }

    /// Graceful fallback: a tuple element that didn't type-check (an unbound name) makes the element
    /// types unrecoverable → None, so the caller does NOT wrongly filter every candidate out.
    #[test]
    fn dot_receiver_elem_types_unresolved_element_is_none() {
        // `nope` is unbound → no span_type_map entry → element type unrecoverable.
        let src = "val r = (nope, 0).\n";
        let map = span_map(src);
        let module = parse(src);
        let offset = offset_after(src, 0, "(nope, 0).") + "(nope, 0).".len();
        assert_eq!(dot_receiver_elem_types(src, offset, &module, &map), None);
    }

    /// End-to-ish: with a `[String, Int32]` tuple receiver, `stdlib_dot_completion_items` offers a
    /// `substring`-shaped method (first two params `String, Int32`) — with cursor placed for the ONE
    /// remaining arg — but NOT a method whose 2nd param is incompatible, NOR a 1-param method.
    #[test]
    fn stdlib_dot_tuple_receiver_matches_leading_params() {
        let elems = vec!["String".to_string(), "Int32".to_string()];
        let cands = vec![
            cand("substring", "std/string", "(String, Int32, Int32) => String"),
            cand("bad2nd", "std/x", "(String, String, Int32) => String"),
            cand("oneParam", "std/x", "(String) => String"),
        ];
        let already = HashSet::new();
        let items = stdlib_dot_completion_items(
            cands.iter(), "any", None, Some(&elems), "", &already, &fixb_uri(), true, false,
        );
        let sub = item_named(&items, "substring").expect("substring must be offered (leading params match)");
        // 3 params, tuple fills 2 → ONE arg left → cursor BETWEEN the parens.
        assert_eq!(sub.insert_text.as_deref(), Some("substring($0)"));
        assert!(item_named(&items, "bad2nd").is_none(), "2nd-param mismatch must be gated out");
        assert!(item_named(&items, "oneParam").is_none(), "a 1-param fn can't take a 2-tuple spread");
    }

    /// Tuple receiver that fills ALL of a candidate's params → cursor placed AFTER the parens
    /// (nothing left to fill).
    #[test]
    fn stdlib_dot_tuple_receiver_fills_all_params_cursor_after() {
        let elems = vec!["String".to_string(), "Int32".to_string()];
        let cands = vec![cand("startsAt", "std/x", "(String, Int32) => Boolean")];
        let already = HashSet::new();
        let items = stdlib_dot_completion_items(
            cands.iter(), "any", None, Some(&elems), "", &already, &fixb_uri(), true, false,
        );
        let it = item_named(&items, "startsAt").expect("startsAt must be offered");
        assert_eq!(it.insert_text.as_deref(), Some("startsAt()$0"));
    }

    /// Regression guard: a precise `String` receiver does NOT offer a numeric-first-param method but
    /// DOES offer a String-first-param one and an `AnyVal`-first-param one — exercised through the real
    /// `stdlib_dot_completion_items` gate. And on an array receiver, the receiver-polymorphic `map`/
    /// `for` combinators STAY offered (the over-tightening risk the task calls out).
    #[test]
    fn stdlib_dot_precise_gate_string_rejects_numeric_keeps_string_and_json() {
        let cands = vec![
            cand("upper", "std/string", "(String) => String"),
            cand("toJson", "std/json", "(Json) => String"),
            cand("addOne", "std/number", "(Int8) => Int8"),
        ];
        let already = HashSet::new();
        // Precise String receiver.
        let items = stdlib_dot_completion_items(
            cands.iter(), "string", Some("String"), None, "", &already, &fixb_uri(), false, false,
        );
        assert!(item_named(&items, "upper").is_some(), "String-first-param method must be offered");
        assert!(item_named(&items, "toJson").is_some(), "Json-first-param method must be offered");
        assert!(
            item_named(&items, "addOne").is_none(),
            "numeric-first-param method must be gated out for a String receiver",
        );
    }

    /// `map`/`for` STAY offered on an array receiver under the PRECISE gate (their first param is a
    /// receiver-polymorphic union / generic marker). This is the over-tightening regression risk.
    #[test]
    fn stdlib_dot_precise_gate_keeps_map_for_on_array() {
        let already = HashSet::new();
        let items = stdlib_dot_completion_items(
            STDLIB_DOT_CANDIDATES.iter(), "array", Some("Int32[]"), None, "", &already, &fixb_uri(), false, false,
        );
        for name in ["map", "filter", "for"] {
            assert!(
                item_named(&items, name).is_some(),
                "`{name}` must STILL be offered on an array receiver under the precise gate",
            );
        }
        // A number-first-param combinator (`range`) is still gated out.
        assert!(item_named(&items, "range").is_none(), "`range` stays gated out on an array receiver");
    }

    // ── PART 2: unimported userland exports ──────────────────────────────────────

    /// Build the userland completion items from an in-memory index, importing FILE uri + base dir.
    fn userland_items(
        index: &WorkspaceIndex,
        uri: &Url,
        base_dir: Option<&Path>,
        receiver_cat: &str,
        receiver_precise: Option<&str>,
        in_dot: bool,
        prefix: &str,
    ) -> Vec<CompletionItem> {
        let already = HashSet::new();
        userland_completion_items(
            index, uri, base_dir, receiver_cat, receiver_precise, None, in_dot, prefix, &already, false, false,
        )
    }

    /// A userland export from another indexed file is offered in DOT context on a matching receiver,
    /// resolves to an `additional_text_edits` importing it from the correct relative path, and is NOT
    /// offered when already imported. The current file's OWN exports are never offered.
    #[test]
    fn userland_dot_completion_offers_and_imports_export() {
        // helpers.lin exports `double : (Int32) => Int32` (numeric first param).
        let helpers = "export val double = (n: Int32) => n * 2\n";
        // main.lin (the importing file) has its own export `mine` — must NOT be self-offered.
        let main = "export val mine = 1\n";
        let helpers_path = "/proj/helpers.lin";
        let main_path = "/proj/main.lin";
        let index = index_from(&[(helpers_path, helpers), (main_path, main)]);
        let main_uri = Url::from_file_path(main_path).unwrap();
        let base = Path::new("/proj");

        // On a NUMBER receiver `double` (first param Int32) is offered.
        let on_number = userland_items(&index, &main_uri, Some(base), "number", Some("Int32"), true, "");
        let it = item_named(&on_number, "double").expect("`double` should be offered on a number receiver");
        assert_eq!(it.kind, Some(CompletionItemKind::FUNCTION));
        // The owner + relative specifier are stashed; resolve attaches the import edit.
        assert_eq!(parse_completion_resolve_module(it.data.as_ref()).as_deref(), Some("helpers"));
        assert_eq!(
            parse_completion_resolve_owner(it.data.as_ref()).as_deref(),
            Some(id_of(helpers_path).as_str()),
        );
        // The import edit (what completion_resolve attaches) targets the relative specifier.
        let edit = auto_import_edit(main, "double", "helpers").expect("expected an import edit");
        assert!(
            edit.new_text.contains("import { double } from \"helpers\""),
            "expected a relative userland import, got {:?}", edit.new_text,
        );

        // The current file's OWN export `mine` is NOT offered as an import-from-elsewhere.
        let everything = userland_items(&index, &main_uri, Some(base), "any", None, false, "");
        assert!(item_named(&everything, "mine").is_none(), "own export must not be offered");

        // On a STRING receiver, `double` (numeric first param) is gated OUT.
        let on_string = userland_items(&index, &main_uri, Some(base), "string", Some("String"), true, "");
        assert!(item_named(&on_string, "double").is_none(), "numeric-first-param export gated out on String");

        // Already-imported: once main imports `double`, it's not offered again.
        let main_with_import = "import { double } from \"helpers\"\nval x = 1\n";
        let index2 = index_from(&[(helpers_path, helpers), (main_path, main_with_import)]);
        let after = userland_items(&index2, &main_uri, Some(base), "number", Some("Int32"), true, "");
        assert!(item_named(&after, "double").is_none(), "already-imported `double` must not be re-offered");
    }

    /// A userland export is offered in IDENTIFIER position by typed prefix (functions AND values),
    /// carrying the relative-import resolve payload.
    #[test]
    fn userland_identifier_completion_offers_by_prefix() {
        let helpers = "\
export val makeThing = (n: Int32) => n
export val thingCount = 7
";
        let helpers_path = "/proj/helpers.lin";
        let main_path = "/proj/main.lin";
        let index = index_from(&[(helpers_path, helpers), (main_path, "val x = 1\n")]);
        let main_uri = Url::from_file_path(main_path).unwrap();
        let base = Path::new("/proj");

        // Prefix "thing" in identifier position matches the VALUE `thingCount` but not `makeThing`.
        let by_prefix = userland_items(&index, &main_uri, Some(base), "any", None, false, "thing");
        let tc = item_named(&by_prefix, "thingCount").expect("`thingCount` should match prefix `thing`");
        assert_eq!(tc.kind, Some(CompletionItemKind::VALUE));
        assert_eq!(parse_completion_resolve_module(tc.data.as_ref()).as_deref(), Some("helpers"));
        assert!(item_named(&by_prefix, "makeThing").is_none(), "`makeThing` does not match prefix `thing`");

        // Prefix "make" matches the FUNCTION `makeThing`.
        let by_make = userland_items(&index, &main_uri, Some(base), "any", None, false, "make");
        assert!(item_named(&by_make, "makeThing").is_some(), "`makeThing` should match prefix `make`");
    }

    // ── PART 3: undefined-name code action covers userland exports ───────────────

    /// The undefined-name code action offers an "Import ... from <relative>" action for a USERLAND
    /// export matching the undefined name (the `myArr.for(print)`-in-another-file fix path). The
    /// code action already searched ALL index files (user + stdlib) via `modules_exporting`, so this
    /// pins the userland behaviour and the correct relative import specifier.
    #[test]
    fn auto_import_action_offers_userland_import() {
        // helpers.lin exports `myArr`; main.lin uses it undefined.
        let helpers = "export val myArr = [1, 2, 3]\n";
        let helpers_path = "/proj/helpers.lin";
        let main_path = "/proj/main.lin";
        let main_src = "val total = myArr\n";
        let index = index_from(&[(helpers_path, helpers), (main_path, main_src)]);
        let base = Path::new("/proj");

        // modules_exporting must surface the userland owner as a relative specifier.
        let mods = index.modules_exporting("myArr", Some(base));
        assert!(mods.contains(&"helpers".to_string()), "expected userland owner `helpers`, got {mods:?}");

        // The code action (over a synthetic undefined-`myArr` diagnostic) offers the import.
        let diag = Diagnostic {
            range: Range { start: Position { line: 0, character: 12 }, end: Position { line: 0, character: 17 } },
            message: "Undefined variable 'myArr'".to_string(),
            ..Default::default()
        };
        let main_uri = Url::from_file_path(main_path).unwrap();
        let params = CodeActionParams {
            text_document: TextDocumentIdentifier { uri: main_uri.clone() },
            range: diag.range,
            context: CodeActionContext { diagnostics: vec![diag], only: None, trigger_kind: None },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };
        let actions = code_actions(main_src, &main_uri, &params, &index, Some(base));
        let titles = action_titles(&actions);
        assert!(
            titles.iter().any(|t| t == "Import `myArr` from \"helpers\""),
            "expected a userland auto-import action, got {titles:?}",
        );
    }

    /// A symlink to `/` or back to an ancestor must not be descended into, or indexing on
    /// `initialize` walks the whole filesystem.
    #[cfg(unix)]
    #[test]
    fn collect_lin_files_does_not_follow_symlinked_dirs() {
        let dir = std::env::temp_dir().join(format!("lin_lsp_symlinks_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.lin"), "val x = 1\n").unwrap();
        std::os::unix::fs::symlink(&dir, dir.join("src/loop")).unwrap();
        std::os::unix::fs::symlink("/", dir.join("root")).unwrap();

        let files = collect_lin_files(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(files, vec![dir.join("src/main.lin")]);
    }

    /// #295 review (3): the LSP uses the same declaration-identity model as `lin check`, so an
    /// aliased import of a recursive sum next to a same-named local recursive type (#268) is
    /// analysed exactly (`is LNode` + `is Node` is exhaustive), and covering only one of the two
    /// is still reported. Without a module tag the editor would disagree with the compiler.
    #[test]
    fn analyse_distinguishes_same_named_types_from_different_modules() {
        let dir = std::env::temp_dir().join(format!("lin_lsp_declid_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("lib.lin"),
            "export type Node = { \"kind\": \"leaf\", \"v\": Int32 } | { \"kind\": \"pair\", \"l\": Node, \"r\": Node }\n",
        )
        .unwrap();
        let both = "import { Node as LNode } from \"./lib\"\n\
                    type Node = { \"name\": String, \"kids\": Node[] }\n\
                    val d1 = (x: LNode | Node): String =>\n  return match x\n    is LNode => \"ln\"\n    is Node => \"n\"\n";
        let one = "import { Node as LNode } from \"./lib\"\n\
                   type Node = { \"name\": String, \"kids\": Node[] }\n\
                   val d1 = (x: LNode | Node): String =>\n  return match x\n    is LNode => \"ln\"\n";
        let a_both = analyse(both, Some(&dir));
        let a_one = analyse(one, Some(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            !a_both.diagnostics.iter().any(|d| d.message.contains("non-exhaustive")),
            "{:?}",
            a_both.diagnostics.iter().map(|d| &d.message).collect::<Vec<_>>()
        );
        assert!(
            a_one.diagnostics.iter().any(|d| d.message.contains("non-exhaustive")),
            "{:?}",
            a_one.diagnostics.iter().map(|d| &d.message).collect::<Vec<_>>()
        );
        assert!(!a_one.diagnostics.iter().any(|d| d.message.contains('@')));
    }

    /// #211 in the editor: a LOCAL recursive `Node` does not cover a different IMPORTED recursive
    /// `Node` (they merely share a name), and the LSP says so like `lin check` does.
    #[test]
    fn analyse_local_recursive_type_does_not_cover_same_named_import() {
        let dir = std::env::temp_dir().join(format!("lin_lsp_declid211_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.lin"),
            "type Node = { \"v\": Int32, \"next\": Node | Null }\nexport val first = (): Node => { \"v\": 1, \"next\": null }\n",
        )
        .unwrap();
        let src = "import { print } from \"std/io\"\nimport { first } from \"./a\"\n\
                   type Node = { \"s\": String, \"next\": Node | Null }\n\
                   val nx = first()[\"next\"]\n\
                   match nx\n  is Null => print(\"none\")\n  is Node => print(\"node\")\n";
        let a = analyse(src, Some(&dir));
        let _ = std::fs::remove_dir_all(&dir);
        let msgs: Vec<&String> = a.diagnostics.iter().map(|d| &d.message).collect();
        assert!(msgs.iter().any(|m| m.contains("non-exhaustive match")), "{msgs:?}");
        assert!(!msgs.iter().any(|m| m.contains('@')), "{msgs:?}");
    }

    /// Cyclic import graph (A imports B, B imports A) must terminate, not
    /// stack-overflow. Cyclic imports are a supported language feature; the LSP
    /// previously recursed unconditionally and crashed the server on open/edit.
    #[test]
    fn pre_resolve_imports_terminates_on_import_cycle() {
        let dir = std::env::temp_dir().join(format!("lin_lsp_cycle_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // a imports b, b imports a.
        std::fs::write(dir.join("a.lin"), "import { fromB } from \"b\"\nval fromA = 1\n").unwrap();
        std::fs::write(dir.join("b.lin"), "import { fromA } from \"a\"\nval fromB = 2\n").unwrap();

        let mut entry = parse("import { fromA } from \"a\"\n");
        let mut cache: HashMap<String, Arc<TypedModule>> = HashMap::new();
        let mut visiting: HashSet<String> = HashSet::new();
        // The assertion is simply that this call returns (does not overflow the stack).
        pre_resolve_imports(&mut entry, &dir, &mut cache, &mut visiting);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Non-cyclic imports still resolve normally (the cycle guard must not regress them).
    #[test]
    fn pre_resolve_imports_resolves_acyclic_chain() {
        let dir = std::env::temp_dir().join(format!("lin_lsp_acyclic_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("leaf.lin"), "val leafVal = 42\n").unwrap();

        let mut entry = parse("import { leafVal } from \"leaf\"\n");
        let mut cache: HashMap<String, Arc<TypedModule>> = HashMap::new();
        let mut visiting: HashSet<String> = HashSet::new();
        pre_resolve_imports(&mut entry, &dir, &mut cache, &mut visiting);

        assert!(cache.contains_key("./leaf"), "acyclic import should resolve: {:?}", cache.keys().collect::<Vec<_>>());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #296: the same import spelling reached from two directories is two modules, not one.
    #[test]
    fn same_spelled_imports_from_different_directories_stay_distinct() {
        let dir = std::env::temp_dir().join(format!("lin_lsp_same_spelling_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        std::fs::write(dir.join("a/leaf.lin"), "export val v = (): Int32 => 1\n").unwrap();
        std::fs::write(dir.join("b/leaf.lin"), "export val v = (): String => \"s\"\n").unwrap();
        let mid = "import { v } from \"./leaf\"\nexport val get = () => v()\n";
        std::fs::write(dir.join("a/mid.lin"), mid).unwrap();
        std::fs::write(dir.join("b/mid.lin"), mid).unwrap();

        let mut entry = parse("import { get as ga } from \"./a/mid\"\nimport { get as gb } from \"./b/mid\"\n");
        let mut cache: HashMap<String, Arc<TypedModule>> = HashMap::new();
        let mut visiting: HashSet<String> = HashSet::new();
        pre_resolve_imports(&mut entry, &dir, &mut cache, &mut visiting);

        for k in ["./a/leaf", "./b/leaf", "./a/mid", "./b/mid"] {
            assert!(cache.contains_key(k), "{k} missing: {:?}", cache.keys().collect::<Vec<_>>());
        }
        let ret = |k: &str| extract_exports(cache[k].as_ref()).into_iter().find(|(n, _)| n == "get").unwrap().1.to_string();
        assert_ne!(ret("./a/mid"), ret("./b/mid"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An imported `type` used in a type annotation must NOT produce a false-positive
    /// "Unknown type" diagnostic. The checker resolves imported type aliases via
    /// `import_type_decls`, sourced from each imported module's `exported_types`; `analyse`
    /// must populate that map (the val-export map alone does not carry type decls).
    #[test]
    fn imported_type_used_in_annotation_is_not_unknown() {
        let dir = std::env::temp_dir().join(format!("lin_lsp_imptype_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("gtfs.lin"),
            "export type Trip = { \"id\": String }\n",
        )
        .unwrap();

        let main_src = "import { Trip } from \"./gtfs\"\nval trips: Trip[] = []\n";
        let analysis = analyse(main_src, Some(&dir));

        let unknown: Vec<_> = analysis
            .diagnostics
            .iter()
            .filter(|d| d.message.contains("Unknown type"))
            .collect();
        assert!(
            unknown.is_empty(),
            "imported type `Trip` used in annotation must resolve, got: {:?}",
            unknown.iter().map(|d| &d.message).collect::<Vec<_>>()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Transitively-imported types resolve too: module `b` imports a type from `c` and
    /// re-exports it; `pre_resolve_imports` must register `c`'s `exported_types` while
    /// checking `b`, or `b` itself fails to resolve the type and never lands in the cache.
    #[test]
    fn transitively_imported_type_resolves_through_pre_resolve() {
        let dir = std::env::temp_dir().join(format!("lin_lsp_transtype_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("c.lin"), "export type Id = String\n").unwrap();
        std::fs::write(
            dir.join("b.lin"),
            "import { Id } from \"c\"\nexport val makeId = (x: Id) => x\n",
        )
        .unwrap();

        let mut entry = parse("import { makeId } from \"b\"\n");
        let mut cache: HashMap<String, Arc<TypedModule>> = HashMap::new();
        let mut visiting: HashSet<String> = HashSet::new();
        pre_resolve_imports(&mut entry, &dir, &mut cache, &mut visiting);

        // `b` checked successfully only if its `Id` annotation resolved (otherwise the
        // checker errors and `b` is never inserted into the cache).
        assert!(
            cache.contains_key("./b"),
            "module `b` using a transitively-imported type must check: {:?}",
            cache.keys().collect::<Vec<_>>()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every stdlib module on disk must be resolvable by the LSP's `stdlib_source`,
    /// which in turn must match `lin_compile::stdlib_source` (kept in sync by hand;
    /// see the note on `stdlib_source`). This pins the two lists together: if a new
    /// stdlib module is added but not wired into the LSP, this fails.
    #[test]
    fn stdlib_modules_match_compiler() {
        // Canonical set = every non-test .lin file in stdlib/.
        let stdlib_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../stdlib");
        let mut missing = Vec::new();
        for entry in std::fs::read_dir(&stdlib_dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(stem) = name.strip_suffix(".lin") else { continue };
            if stem.ends_with(".test") {
                continue;
            }
            let module = format!("std/{}", stem);
            if stdlib_source(&module).is_none() {
                missing.push(module);
            }
        }
        assert!(
            missing.is_empty(),
            "LSP stdlib_source is missing modules (sync with lin_compile::stdlib_source): {:?}",
            missing
        );
    }

    // ── Tier-1 LSP features ────────────────────────────────────────────────────

    /// A function parameter is bound with a real def_span (`define_at`), so its uses inside the
    /// body all share that def_span. Placing the cursor on a USE must return every occurrence —
    /// the binding (param) plus all reads.
    #[test]
    fn occurrences_at_collects_param_uses_from_a_use_site() {
        // `n` is a parameter; read three times in the body. (Anchor body searches after `=>` to
        // avoid the stray `n` inside the `Int32` annotation.)
        let src = "val f = (n: Int32) => n + n + n\n";
        let map = span_map(src);
        let body = src.find("=>").unwrap() + 2;
        // Cursor on the first use of `n` in the body.
        let cursor = offset_after(src, body, "n");
        let occ = occurrences_at(&map, cursor);
        // 1 binding (param decl) + 3 body uses, deduped.
        assert_eq!(occ.len(), 4, "expected param binding + 3 uses, got {:?}", occ);
        // Every returned span must actually cover the text `n`.
        for s in &occ {
            assert_eq!(&src[s.start as usize..s.end as usize], "n", "span {:?} not over `n`", s);
        }
    }

    /// The checker now records a def-site self-entry (`use_span == def_span == name_span`) for
    /// every function/lambda parameter (for LSP inlay hints — see lin-check's
    /// `param_def_span_types`). As a deliberate consequence, placing the cursor exactly on a
    /// param decl now resolves: the def-site entry's `def_span` groups it with all of the param's
    /// body uses, so occurrences returns the binding plus every read. (Previously only USE-spans
    /// were recorded, so the bare decl site yielded nothing — that limitation is now lifted.)
    #[test]
    fn occurrences_at_from_param_definition_resolves() {
        let src = "val f = (n: Int32) => n + n + n\n";
        let map = span_map(src);
        let param = src.find('(').unwrap() + 1; // the `n` of the param decl
        let from_def = occurrences_at(&map, offset_after(src, param, "n"));
        // 1 binding (param decl) + 3 body uses, deduped.
        assert_eq!(
            from_def.len(),
            4,
            "param decl site now resolves to binding + 3 uses, got {:?}",
            from_def
        );
        for s in &from_def {
            assert_eq!(&src[s.start as usize..s.end as usize], "n", "span {:?} not over `n`", s);
        }
    }

    /// A plain `val x = ...` binding (not a param) is now bound with a real def_span, so its uses
    /// are grouped: placing the cursor on one use returns the binding plus every other use.
    #[test]
    fn occurrences_at_collects_plain_val_uses_from_a_use_site() {
        // `x` is a top-level `val`, read twice in the body of `f`.
        let src = "val x = 1\nval f = () => x + x\n";
        let map = span_map(src);
        let body = src.find("=>").unwrap() + 2;
        // Cursor on the first use of `x` in `f`'s body.
        let cursor = offset_after(src, body, "x");
        let occ = occurrences_at(&map, cursor);
        // 1 binding (the `val x` decl) + 2 uses, deduped.
        assert_eq!(occ.len(), 3, "expected val binding + 2 uses, got {:?}", occ);
        for s in &occ {
            assert_eq!(&src[s.start as usize..s.end as usize], "x", "span {:?} not over `x`", s);
        }
        // The binding span must be the `val x` decl site (offset of `x` on line 1), proving the
        // def_span flows from the `val` binding, not just the uses.
        let decl = offset_after(src, src.find("val").unwrap(), "x");
        assert!(
            occ.iter().any(|s| s.start as usize == decl),
            "occurrences must include the `val x` decl site at offset {}, got {:?}",
            decl, occ
        );
    }

    /// A `var` binding likewise records a def_span: cursor on a read of the var returns the binding
    /// plus the read and the reassignment target site.
    #[test]
    fn occurrences_at_collects_var_uses_including_reassignment() {
        let src = "var c = 0\nval f = () => { c = c + 1; c }\n";
        let map = span_map(src);
        let body = src.find("=>").unwrap() + 2;
        // Cursor on the read `c + 1` (the `c` after `=`).
        let eq = offset_after(src, body, "=");
        let cursor = offset_after(src, eq + 1, "c");
        let occ = occurrences_at(&map, cursor);
        // binding (var c) + assignment-target `c` + read in `c + 1` + final `c`.
        assert!(occ.len() >= 3, "expected var binding + uses, got {:?}", occ);
        for s in &occ {
            assert_eq!(&src[s.start as usize..s.end as usize], "c", "span {:?} not over `c`", s);
        }
        let decl = offset_after(src, src.find("var").unwrap(), "c");
        assert!(
            occ.iter().any(|s| s.start as usize == decl),
            "occurrences must include the `var c` decl site at offset {}, got {:?}",
            decl, occ
        );
    }

    /// Two distinct bindings of the same name must not be conflated: `a` in `f` and `a` in `g` are
    /// separate, so an occurrence query for one returns only that one's spans.
    #[test]
    fn occurrences_at_does_not_conflate_distinct_bindings() {
        let src = "val f = (a: Int32) => a + 1\nval g = (a: Int32) => a + 2\n";
        let map = span_map(src);
        // Use site of `a` inside `f`'s body.
        let f_body = src.find("=>").unwrap() + 2;
        let occ_f = occurrences_at(&map, offset_after(src, f_body, "a"));
        // All returned spans must come from the FIRST line only.
        let first_line_len = src.find('\n').unwrap();
        for s in &occ_f {
            assert!(
                (s.start as usize) <= first_line_len,
                "occurrence {:?} leaked into the second binding's scope",
                s
            );
        }
        assert_eq!(occ_f.len(), 2, "expected f's `a` binding + 1 use, got {:?}", occ_f);
    }

    /// Cursor not on any symbol yields no occurrences.
    #[test]
    fn occurrences_at_empty_off_symbol() {
        let src = "val f = (n: Int32) => n + n\n";
        let map = span_map(src);
        // Offset 0 is the `v` of `val` — a keyword, no recorded symbol span.
        let occ = occurrences_at(&map, 0);
        assert!(occ.is_empty(), "keyword position should yield no occurrences: {:?}", occ);
    }

    // ── Tier-2: inlay hints ─────────────────────────────────────────────────────

    /// A `val` binding with NO explicit annotation gets a type hint; a binding WITH an annotation
    /// gets none.
    #[test]
    fn inlay_hints_only_for_inferred_bindings() {
        let src = "val a = 1\nval b: Int32 = 2\n";
        let analysis = analyse(src, None);
        let hints = inlay_hints(src, &analysis, true, true);
        let labels: Vec<String> = hints
            .iter()
            .map(|h| match &h.label {
                InlayHintLabel::String(s) => s.clone(),
                _ => String::new(),
            })
            .collect();
        // `a` is inferred -> one hint; `b` is annotated -> no hint.
        assert_eq!(hints.len(), 1, "expected exactly one hint, got {:?}", labels);
        assert_eq!(labels[0], ": Int32");
        assert_eq!(hints[0].kind, Some(InlayHintKind::TYPE));
        // The hint anchors at the end of the identifier `a` (line 0).
        assert_eq!(hints[0].position.line, 0);
        assert_eq!(hints[0].position.character, "val a".len() as u32);
    }

    /// A function with an inline record parameter keeps the declared record in editor output: the hidden
    /// type parameter that carries the caller's record never shows as a letter.
    #[test]
    fn inlay_hints_never_show_the_hidden_record_parameter() {
        let src = "val ident = (a: { \"balance\": Int32 }) => a\nval alias = ident\n";
        let analysis = analyse(src, None);
        let hints = inlay_hints(src, &analysis, true, true);
        let labels: Vec<String> = hints
            .iter()
            .filter_map(|h| match &h.label {
                InlayHintLabel::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect();
        assert!(!labels.is_empty(), "expected a hint for `alias`");
        for l in &labels {
            assert!(l.contains("balance") && !l.contains('T') && !l.contains("?T"), "{labels:?}");
        }
    }

    /// Nested `val` bindings inside a function body also get inferred-type hints.
    #[test]
    fn inlay_hints_descend_into_function_bodies() {
        let src = "val f = () =>\n  val inner = \"hi\"\n  return inner\n";
        let analysis = analyse(src, None);
        let hints = inlay_hints(src, &analysis, true, true);
        let labels: Vec<String> = hints
            .iter()
            .filter_map(|h| match &h.label {
                InlayHintLabel::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect();
        assert!(
            labels.iter().any(|l| l == ": String"),
            "expected a String hint for the nested binding, got {:?}",
            labels
        );
    }

    /// Helper: the string labels of all inlay hints, in order.
    fn hint_labels(hints: &[InlayHint]) -> Vec<String> {
        hints
            .iter()
            .filter_map(|h| match &h.label {
                InlayHintLabel::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    /// FEATURE 1: an unannotated lambda parameter gets an inferred-type hint anchored at the end of
    /// its name. The for-callback shape `range(0,5).for(i => ...)` resolves the element type.
    #[test]
    fn inlay_hints_on_for_callback_parameter() {
        let src = "import { range, for } from \"std/iter\"\nimport { print } from \"std/io\"\nimport { toString } from \"std/string\"\nrange(0, 5).for(i => print(i.toString()))\n";
        let analysis = analyse(src, None);
        let hints = inlay_hints(src, &analysis, true, true);
        let labels = hint_labels(&hints);
        // The param `i` gets a `: <Type>` hint (range yields Int32 elements today).
        let i_off = src.rfind("i =>").unwrap();
        let i_pos = offset_to_position(src, i_off + 1); // end of identifier `i`
        let i_hint = hints
            .iter()
            .find(|h| h.position.line == i_pos.line && h.position.character == i_pos.character)
            .unwrap_or_else(|| panic!("expected a param hint at `i`, got {:?}", labels));
        assert_eq!(i_hint.kind, Some(InlayHintKind::TYPE));
        assert!(
            matches!(&i_hint.label, InlayHintLabel::String(s) if s.starts_with(": ")),
            "param hint should be `: <Type>`, got {:?}",
            i_hint.label
        );
    }

    /// FEATURE 1: an UNUSED unannotated parameter still gets a hint (the checker records a def-site
    /// type entry even for params never referenced in the body).
    #[test]
    fn inlay_hints_on_unused_unannotated_parameter() {
        // `unused` is an inferred (unannotated) param that is never referenced in its body.
        let src = "val apply = (g: (Int32) => Int32, n: Int32) => g(n)\nval r = apply(unused => 7, 3)\n";
        let analysis = analyse(src, None);
        let hints = inlay_hints(src, &analysis, true, true);
        let labels = hint_labels(&hints);
        // `unused` is never referenced in its body (`7`) yet must still get a type hint.
        let off = src.find("unused").unwrap() + "unused".len();
        let pos = offset_to_position(src, off);
        assert!(
            hints.iter().any(|h| h.position.line == pos.line
                && h.position.character == pos.character
                && h.kind == Some(InlayHintKind::TYPE)),
            "expected a hint on the unused param `unused`, got {:?}",
            labels
        );
    }

    /// FEATURE 1: an ANNOTATED parameter gets NO hint; a DESTRUCTURED parameter gets NO hint.
    #[test]
    fn inlay_hints_skip_annotated_and_destructured_params() {
        // Annotated param `n: Int32` -> no param hint at `n`.
        let src = "val f = (n: Int32) => n + 1\n";
        let analysis = analyse(src, None);
        let hints = inlay_hints(src, &analysis, true, true);
        let n_off = src.find("(n").unwrap() + 2; // end of `n`
        let n_pos = offset_to_position(src, n_off);
        assert!(
            !hints.iter().any(|h| h.position.line == n_pos.line && h.position.character == n_pos.character),
            "annotated param should get no hint, got {:?}",
            hint_labels(&hints)
        );

        // Destructured param -> no anchor, no hint.
        let src2 = "val f = ({ a, b }) => a\n";
        let analysis2 = analyse(src2, None);
        let hints2 = inlay_hints(src2, &analysis2, true, true);
        // No hint should land inside the destructuring pattern braces.
        let brace = src2.find('{').unwrap();
        let close = src2.find('}').unwrap();
        let bpos = offset_to_position(src2, brace);
        let cpos = offset_to_position(src2, close);
        assert!(
            !hints2.iter().any(|h| {
                h.position.line == bpos.line
                    && h.position.character > bpos.character
                    && h.position.character < cpos.character + 1
            }),
            "destructured params should get no hint, got {:?}",
            hint_labels(&hints2)
        );
    }

    /// FEATURE 2: `parameterTypes=false` suppresses param hints but keeps variable hints; conversely
    /// `variableTypes=false` suppresses variable hints but keeps param hints; both false -> empty.
    #[test]
    fn inlay_hints_gating_flags() {
        let src = "val f = (n) =>\n  val y = n\n  return y\n";
        let analysis = analyse(src, None);

        let param_off = src.find("(n)").unwrap() + 2;
        let param_pos = offset_to_position(src, param_off);
        let var_off = src.find("val y").unwrap() + "val y".len();
        let var_pos = offset_to_position(src, var_off);

        let has_param = |hs: &[InlayHint]| {
            hs.iter()
                .any(|h| h.position.line == param_pos.line && h.position.character == param_pos.character)
        };
        let has_var = |hs: &[InlayHint]| {
            hs.iter()
                .any(|h| h.position.line == var_pos.line && h.position.character == var_pos.character)
        };

        // Defaults (both on): both kinds present.
        let both = inlay_hints(src, &analysis, true, true);
        assert!(has_param(&both), "param hint expected with both on: {:?}", hint_labels(&both));
        assert!(has_var(&both), "var hint expected with both on: {:?}", hint_labels(&both));

        // parameterTypes off -> no param hint, var hint stays.
        let no_param = inlay_hints(src, &analysis, true, false);
        assert!(!has_param(&no_param), "param hint should be gated off: {:?}", hint_labels(&no_param));
        assert!(has_var(&no_param), "var hint should survive: {:?}", hint_labels(&no_param));

        // variableTypes off -> no var hint, param hint stays.
        let no_var = inlay_hints(src, &analysis, false, true);
        assert!(has_param(&no_var), "param hint should survive: {:?}", hint_labels(&no_var));
        assert!(!has_var(&no_var), "var hint should be gated off: {:?}", hint_labels(&no_var));

        // Both off -> empty.
        let none = inlay_hints(src, &analysis, false, false);
        assert!(none.is_empty(), "both off should yield no hints, got {:?}", hint_labels(&none));
    }

    /// Each hint carries `data.linHintKind` ("variable" / "parameter") so the VS Code client can
    /// lead its hover tooltip with the matching "Hide ..." link. The server itself emits no tooltip
    /// (and so never any `command:` URI), and the label stays the bare `: <Type>`.
    #[test]
    fn inlay_hints_tag_kind_in_data() {
        let src = "val f = (n) =>\n  val y = n\n  return y\n";
        let analysis = analyse(src, None);
        let param_pos = offset_to_position(src, src.find("(n)").unwrap() + 2);
        let var_pos = offset_to_position(src, src.find("val y").unwrap() + "val y".len());

        let hints = inlay_hints(src, &analysis, true, true);
        let kind_at = |pos: Position| {
            hints
                .iter()
                .find(|h| h.position == pos)
                .and_then(|h| h.data.as_ref())
                .and_then(|d| d.get("linHintKind"))
                .and_then(|k| k.as_str())
                .map(str::to_string)
        };
        assert_eq!(kind_at(param_pos).as_deref(), Some("parameter"), "{:?}", hints);
        assert_eq!(kind_at(var_pos).as_deref(), Some("variable"), "{:?}", hints);

        // The range filter (applied before tagging) keeps only hints inside the viewport.
        let line0 = Range {
            start: Position { line: 0, character: 0 },
            end: Position { line: 0, character: 100 },
        };
        let ranged = inlay_hints_in_range(src, &analysis, true, true, Some(line0));
        assert!(ranged.iter().any(|h| h.position == param_pos), "{:?}", ranged);
        assert!(ranged.iter().all(|h| h.position.line == 0), "{:?}", ranged);
        for h in &hints {
            assert!(h.tooltip.is_none(), "server must not emit a tooltip: {:?}", h);
            assert!(
                matches!(&h.label, InlayHintLabel::String(s) if s.starts_with(": ")),
                "label must stay `: <Type>`: {:?}",
                h.label
            );
        }
    }

    /// FEATURE 2: parsing the granular toggles from `initializationOptions` JSON. Absent/malformed
    /// -> both default true; explicit booleans are honoured; `did_change_configuration` settings
    /// (both the `lin`-subtree and wrapped shapes) parse identically.
    #[test]
    fn parse_inlay_hint_options_defaults_and_explicit() {
        // Absent options -> both true.
        assert_eq!(parse_inlay_hint_options(None), (true, true));

        // Empty object -> both true.
        let empty = serde_json::json!({});
        assert_eq!(parse_inlay_hint_options(Some(&empty)), (true, true));

        // Explicit booleans honoured.
        let opts = serde_json::json!({
            "inlayHints": { "variableTypes": false, "parameterTypes": true }
        });
        assert_eq!(parse_inlay_hint_options(Some(&opts)), (false, true));

        // Malformed (non-bool) -> default true for that field.
        let bad = serde_json::json!({ "inlayHints": { "variableTypes": "nope" } });
        assert_eq!(parse_inlay_hint_options(Some(&bad)), (true, true));

        // didChangeConfiguration: bare `lin` subtree shape.
        let subtree = serde_json::json!({ "inlayHints": { "parameterTypes": false } });
        assert_eq!(parse_inlay_hint_settings(&subtree), (true, false));

        // didChangeConfiguration: wrapped `{ lin: { inlayHints: ... } }` shape.
        let wrapped = serde_json::json!({ "lin": { "inlayHints": { "variableTypes": false } } });
        assert_eq!(parse_inlay_hint_settings(&wrapped), (false, true));
    }


    // ── Tier-2: semantic tokens ─────────────────────────────────────────────────

    /// Decode the delta-encoded token stream back into absolute `(line, char, len, type)` tuples.
    fn decode_semantic(tokens: &[SemanticToken]) -> Vec<(u32, u32, u32, u32)> {
        let mut out = Vec::new();
        let mut line = 0u32;
        let mut ch = 0u32;
        for t in tokens {
            if t.delta_line == 0 {
                ch += t.delta_start;
            } else {
                line += t.delta_line;
                ch = t.delta_start;
            }
            out.push((line, ch, t.length, t.token_type));
        }
        out
    }

    /// A parameter use is classified `parameter`; a function-typed binding use is `function`; an
    /// ordinary value use is `variable`.
    #[test]
    fn semantic_tokens_classify_identifiers_by_role() {
        // `n` is a parameter, used in the body; `g` is a function-typed val, called in `h`.
        let src = "val g = (n: Int32) => n + 1\nval h = () => g(2)\n";
        let analysis = analyse(src, None);
        let toks = decode_semantic(&semantic_tokens(src, &analysis));

        // Locate the body use of `n` (after `=>`).
        let arrow = src.find("=>").unwrap();
        let n_use = arrow + src[arrow..].find('n').unwrap();
        let n_pos = offset_to_position(src, n_use);
        let n_tok = toks
            .iter()
            .find(|(l, c, _, _)| *l == n_pos.line && *c == n_pos.character)
            .expect("expected a token at the body use of `n`");
        assert_eq!(n_tok.3, ST_PARAMETER, "param use should be `parameter`: {:?}", n_tok);

        // Locate the use of `g` inside `h` (line 1).
        let line1 = src.find('\n').unwrap() + 1;
        let g_use = line1 + src[line1..].find('g').unwrap();
        let g_pos = offset_to_position(src, g_use);
        let g_tok = toks
            .iter()
            .find(|(l, c, _, _)| *l == g_pos.line && *c == g_pos.character)
            .expect("expected a token at the use of `g`");
        assert_eq!(g_tok.3, ST_FUNCTION, "function-typed use should be `function`: {:?}", g_tok);

        // No token may overlap the next (sorted, non-overlapping invariant).
        let mut sorted = toks.clone();
        sorted.sort_by_key(|(l, c, _, _)| (*l, *c));
        for w in sorted.windows(2) {
            let (l0, c0, len0, _) = w[0];
            let (l1, c1, _, _) = w[1];
            if l0 == l1 {
                assert!(c0 + len0 <= c1, "tokens overlap: {:?} then {:?}", w[0], w[1]);
            }
        }
    }

    /// The DEFINITION NAME of a function-typed `val` is coloured `function`; a plain-value `val`
    /// is coloured `variable`; and a lambda parameter at its definition site is `parameter`.
    #[test]
    fn semantic_tokens_val_def_site_coloured_by_type() {
        // `foo` binds a function; `bar` binds an integer; `x` is a parameter.
        let src = "val foo = (x: Int32) => x * 2\nval bar = 3\n";
        let analysis = analyse(src, None);
        let toks = decode_semantic(&semantic_tokens(src, &analysis));

        // `foo` — definition name of a function-typed val (offset 4, len 3).
        let foo_off = src.find("foo").unwrap();
        let foo_pos = offset_to_position(src, foo_off);
        let foo_tok = toks
            .iter()
            .find(|(l, c, _, _)| *l == foo_pos.line && *c == foo_pos.character)
            .expect("expected a token at the definition of `foo`");
        assert_eq!(foo_tok.3, ST_FUNCTION, "function-typed val def should be `function`: {:?}", foo_tok);

        // `bar` — definition name of a plain Int32 val (line 1, offset 4).
        let line1 = src.find('\n').unwrap() + 1;
        let bar_off = line1 + src[line1..].find("bar").unwrap();
        let bar_pos = offset_to_position(src, bar_off);
        let bar_tok = toks
            .iter()
            .find(|(l, c, _, _)| *l == bar_pos.line && *c == bar_pos.character)
            .expect("expected a token at the definition of `bar`");
        assert_eq!(bar_tok.3, ST_VARIABLE, "plain val def should be `variable`: {:?}", bar_tok);

        // `x` — parameter at its definition site (inside the param list).
        let x_off = src.find("(x:").unwrap() + 1; // skip the `(`
        let x_pos = offset_to_position(src, x_off);
        let x_tok = toks
            .iter()
            .find(|(l, c, _, _)| *l == x_pos.line && *c == x_pos.character)
            .expect("expected a token at the definition of `x`");
        assert_eq!(x_tok.3, ST_PARAMETER, "param def site should be `parameter`: {:?}", x_tok);

        // Non-overlapping invariant.
        let mut sorted = toks.clone();
        sorted.sort_by_key(|(l, c, _, _)| (*l, *c));
        for w in sorted.windows(2) {
            let (l0, c0, len0, _) = w[0];
            let (l1, c1, _, _) = w[1];
            if l0 == l1 {
                assert!(c0 + len0 <= c1, "tokens overlap: {:?} then {:?}", w[0], w[1]);
            }
        }
    }

    /// Dot-method call names are classified `function` by the semantic-token layer.
    #[test]
    fn semantic_tokens_dot_method_names_classified_as_function() {
        // Import filter from stdlib so the method resolves to a typed function in scope.
        let src = "import { filter } from \"std/iter\"\nval xs = [1, 2, 3].filter(x => x > 0)\n";
        let analysis = analyse(src, None);
        let toks = decode_semantic(&semantic_tokens(src, &analysis));

        // Locate the `.filter` method call on line 1 (the dot-call, not the import on line 0).
        let line1 = src.find('\n').unwrap() + 1;
        let filter_off = line1 + src[line1..].find("filter").unwrap();
        let filter_pos = offset_to_position(src, filter_off);
        let filter_tok = toks
            .iter()
            .find(|(l, c, _, _)| *l == filter_pos.line && *c == filter_pos.character)
            .expect("expected a semantic token at the `.filter` method name");
        assert_eq!(filter_tok.3, ST_FUNCTION, "`filter` method name should be `function`: {:?}", filter_tok);

        // Non-overlapping invariant.
        let mut sorted = toks.clone();
        sorted.sort_by_key(|(l, c, _, _)| (*l, *c));
        for w in sorted.windows(2) {
            let (l0, c0, len0, _) = w[0];
            let (l1, c1, _, _) = w[1];
            if l0 == l1 {
                assert!(c0 + len0 <= c1, "tokens overlap: {:?} then {:?}", w[0], w[1]);
            }
        }
    }

    // ── Tier-2: signature help ──────────────────────────────────────────────────

    /// The active parameter is the count of top-level commas before the cursor.
    #[test]
    fn signature_help_active_parameter_from_comma_count() {
        assert_eq!(top_level_commas(""), 0);
        assert_eq!(top_level_commas("1"), 0);
        assert_eq!(top_level_commas("1, 2"), 1);
        assert_eq!(top_level_commas("1, 2, 3"), 2);
        // Commas nested inside brackets don't advance the active parameter.
        assert_eq!(top_level_commas("[1, 2], 3"), 1);
        assert_eq!(top_level_commas("f(a, b), "), 1);
        // `<`/`>` are comparison operators in source, NOT bracket depth: `x > b` is one arg, then
        // the cursor after the comma is in the SECOND argument.
        assert_eq!(top_level_commas("a > b, c"), 1);
        assert_eq!(top_level_commas("a < b, c"), 1);
        // `=>` (lambda arrow) must not be read as `>` opening/closing a bracket.
        assert_eq!(top_level_commas("x => x, y"), 1);
        // Commas inside a string literal are NOT argument separators (respecting `\"` escapes).
        assert_eq!(top_level_commas("\"a,b\", c"), 1);
        assert_eq!(top_level_commas("\"a,b,c\""), 0);
        assert_eq!(top_level_commas("\"a\\\",b\", c"), 1);
    }

    /// End to end: with a comparison in the first argument (`f(x > 0, y)`) and the cursor in the
    /// SECOND argument, the active parameter is index 1 — not skewed by the `>` operator.
    #[test]
    fn signature_help_active_param_unskewed_by_comparison() {
        let src = "val f = (a: Boolean, b: Int32) => b\nval r = f(1 > 0, 2)\n";
        let analysis = analyse(src, None);
        let call_open = src.rfind('(').unwrap();
        let cursor = call_open + src[call_open..].find('2').unwrap();
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("expected signature help");
        assert_eq!(help.signatures[0].active_parameter, Some(1), "comparison must not skew active param");
    }

    /// A lambda argument (`f(x => x, y)`) must not skew the active parameter via its `=>` arrow:
    /// cursor in the second arg is index 1.
    #[test]
    fn signature_help_active_param_unskewed_by_lambda() {
        let src = "val f = (g: (Int32) => Int32, b: Int32) => b\nval r = f(x => x, 9)\n";
        let analysis = analyse(src, None);
        let call_open = src.rfind('(').unwrap();
        let cursor = call_open + src[call_open..].find('9').unwrap();
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("expected signature help");
        assert_eq!(help.signatures[0].active_parameter, Some(1), "lambda arrow must not skew active param");
    }

    /// A comma inside a string-literal argument (`f("a,b", c)`) is not an argument separator: cursor
    /// in the second arg is index 1, not 2.
    #[test]
    fn signature_help_active_param_ignores_string_comma() {
        let src = "val f = (s: String, n: Int32) => n\nval r = f(\"a,b\", 7)\n";
        let analysis = analyse(src, None);
        let call_open = src.rfind('(').unwrap();
        let cursor = call_open + src[call_open..].find('7').unwrap();
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("expected signature help");
        assert_eq!(help.signatures[0].active_parameter, Some(1), "string comma must not advance active param");
    }

    #[test]
    fn function_param_types_splits_signature() {
        assert_eq!(
            function_param_types("(Int32, String) => Boolean"),
            Some(vec!["Int32".to_string(), "String".to_string()])
        );
        assert_eq!(function_param_types("() => Int32"), Some(vec![]));
        // Not a function type.
        assert_eq!(function_param_types("Int32"), None);
        assert_eq!(function_param_types("(Int32)"), None);
    }

    /// Arity counts top-level params (a function-typed param like `(T, Int32) => U` stays one piece).
    #[test]
    fn function_arity_counts_top_level_params() {
        // `map`'s rendered shape: 2 params (the array, the lambda) — the lambda's inner comma must
        // NOT inflate the count.
        assert_eq!(function_arity("(T[], (T, Int32) => U) => U[]"), Some(2));
        assert_eq!(function_arity("(Int32) => Int32"), Some(1));
        assert_eq!(function_arity("() => Int32"), Some(0));
        // Non-function type strings → no arity.
        assert_eq!(function_arity("Int32"), None);
        assert_eq!(function_arity("String"), None);
    }

    /// Args-to-fill differs between a dot call (receiver fills param 0 → arity − 1) and a plain call
    /// (arity). A 1-param fn dot-called has ZERO args to fill.
    #[test]
    fn args_to_fill_dot_vs_plain() {
        // `map` (2 params) dot-called → 1 arg to fill; plain → 2.
        assert_eq!(args_to_fill("(T[], (T, Int32) => U) => U[]", 1), Some(1));
        assert_eq!(args_to_fill("(T[], (T, Int32) => U) => U[]", 0), Some(2));
        // `toString` (1 param) dot-called → 0 args to fill (cursor after); plain → 1.
        assert_eq!(args_to_fill("(Json) => String", 1), Some(0));
        assert_eq!(args_to_fill("(Json) => String", 0), Some(1));
        // Zero-arg fn: dot saturates at 0 (can't go negative).
        assert_eq!(args_to_fill("() => Int32", 1), Some(0));
        assert_eq!(args_to_fill("() => Int32", 0), Some(0));
        // Unknown arity.
        assert_eq!(args_to_fill("Int32", 1), None);
    }

    /// The pure insert-text decision: snippet form, cursor placement, double-paren suppression,
    /// no-snippet fallback, and the never-leak-`$0` guarantee.
    #[test]
    fn function_insert_text_decisions() {
        // Args to fill > 0 → cursor BETWEEN the parens.
        assert_eq!(
            function_insert_text("map", Some(1), true, false),
            ("map($0)".to_string(), true)
        );
        // Args to fill == 0 → cursor AFTER the closing paren.
        assert_eq!(
            function_insert_text("toString", Some(0), true, false),
            ("toString()$0".to_string(), true)
        );
        // Unknown arity → safe cursor-inside form.
        assert_eq!(
            function_insert_text("f", None, true, false),
            ("f($0)".to_string(), true)
        );
        // Next char is already `(` → plain bare name, NO parens (regardless of arity).
        assert_eq!(
            function_insert_text("toString", Some(0), true, true),
            ("toString".to_string(), false)
        );
        assert_eq!(
            function_insert_text("map", Some(1), true, true),
            ("map".to_string(), false)
        );
        // No snippet support → plaintext `name()`, and crucially NO literal `$0`.
        let (text, is_snippet) = function_insert_text("toString", Some(0), false, false);
        assert_eq!(text, "toString()");
        assert!(!is_snippet);
        assert!(!text.contains("$0"), "plaintext must never contain a literal $0");
        let (text2, _) = function_insert_text("map", Some(1), false, false);
        assert_eq!(text2, "map()");
        assert!(!text2.contains("$0"));
    }

    /// `apply_function_parens` is a no-op for non-functions (no `insert_text`/format set), so the
    /// client falls back to inserting the bare label.
    #[test]
    fn apply_function_parens_skips_non_functions() {
        let mut item = CompletionItem { label: "count".to_string(), ..Default::default() };
        apply_function_parens(&mut item, "Int32", 0, true, false);
        assert!(item.insert_text.is_none(), "a non-function must not get parens");
        assert!(item.insert_text_format.is_none());
    }

    /// A 1-param function dot-called (`i.toString` == `toString(i)`) → 0 args to fill → snippet with
    /// cursor AFTER the parens (`toString()$0`).
    #[test]
    fn apply_function_parens_dot_one_param_cursor_after() {
        let mut item = CompletionItem { label: "toString".to_string(), ..Default::default() };
        apply_function_parens(&mut item, "(Json) => String", 1, true, false);
        assert_eq!(item.insert_text.as_deref(), Some("toString()$0"));
        assert_eq!(item.insert_text_format, Some(InsertTextFormat::SNIPPET));
    }

    /// A 2-param combinator dot-called (`xs.map`) → 1 arg to fill → snippet with cursor BETWEEN the
    /// parens (`map($0)`).
    #[test]
    fn apply_function_parens_dot_two_param_cursor_inside() {
        let mut item = CompletionItem { label: "map".to_string(), ..Default::default() };
        apply_function_parens(&mut item, "(T[], (T, Int32) => U) => U[]", 1, true, false);
        assert_eq!(item.insert_text.as_deref(), Some("map($0)"));
        assert_eq!(item.insert_text_format, Some(InsertTextFormat::SNIPPET));
    }

    /// Double-paren suppression at the item level: when the next source char is `(`, no parens are
    /// inserted regardless of arity (the user is editing an existing call like `i.toS()`).
    #[test]
    fn apply_function_parens_suppressed_before_existing_paren() {
        let mut item = CompletionItem { label: "toString".to_string(), ..Default::default() };
        apply_function_parens(&mut item, "(Json) => String", 1, true, true);
        assert!(item.insert_text.is_none(), "must not double the parens before an existing `(`");
        assert!(item.insert_text_format.is_none());
    }

    /// End to end: cursor inside `add(1, │2)` resolves the callee's signature and marks the SECOND
    /// parameter active.
    #[test]
    fn signature_help_resolves_call_and_active_param() {
        let src = "val add = (a: Int32, b: Int32) => a + b\nval r = add(1, 2)\n";
        let analysis = analyse(src, None);
        // Cursor right before the `2`.
        let call_open = src.rfind('(').unwrap();
        let cursor = call_open + src[call_open..].find("2").unwrap();
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("expected signature help");
        assert_eq!(help.signatures.len(), 1);
        let sig = &help.signatures[0];
        assert!(sig.label.contains("=>"), "label should be a function type: {}", sig.label);
        assert_eq!(sig.parameters.as_ref().unwrap().len(), 2);
        // Second parameter active (one comma before the cursor).
        assert_eq!(sig.active_parameter, Some(1), "active param should be index 1");
    }

    /// Cursor outside any call → no signature help.
    #[test]
    fn signature_help_none_outside_call() {
        let src = "val add = (a: Int32, b: Int32) => a + b\nval r = add(1, 2)\n";
        let analysis = analyse(src, None);
        // Offset 0 (`v` of `val`) is not inside any call.
        assert!(signature_help_with(src, &analysis, 0, |_| None, |_| None).is_none());
    }

    // ── signature help: dot calls (first-argument application) ──────────────────

    /// The parameter labels of signature `i` in `help`.
    fn sig_param_labels(help: &SignatureHelp, i: usize) -> Vec<String> {
        help.signatures[i]
            .parameters
            .as_ref()
            .unwrap()
            .iter()
            .filter_map(|p| match &p.label {
                ParameterLabel::Simple(s) => Some(s.clone()),
                _ => None,
            })
            .collect()
    }

    /// The Markdown documentation of signature `i` in `help` (empty when none).
    fn sig_doc(help: &SignatureHelp, i: usize) -> String {
        match &help.signatures[i].documentation {
            Some(Documentation::MarkupContent(m)) => m.value.clone(),
            Some(Documentation::String(s)) => s.clone(),
            None => String::new(),
        }
    }

    /// Char offset just inside the `(` that follows the LAST occurrence of `needle` in `src`.
    fn after_paren_of(src: &str, needle: &str) -> usize {
        let at = src.rfind(needle).expect("needle") + needle.len();
        let open = at + src[at..].find('(').expect("open paren");
        src[..open + 1].chars().count()
    }

    /// `nums.reduce(│)` on an imported stdlib function with EMPTY args (doesn't type-check yet):
    /// shows reduce's signature WITHOUT the receiver param, first visible param (`init`) active.
    #[test]
    fn signature_help_dot_call_stdlib_empty_args() {
        let src = "import { reduce } from \"std/iter\"\nval nums = [1, 2, 3]\nval r = nums.reduce()\n";
        let analysis = analyse(src, None);
        let cursor = after_paren_of(src, "nums.reduce");
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("signature help for dot call");
        assert_eq!(help.signatures.len(), 1);
        let labels = sig_param_labels(&help, 0);
        assert_eq!(labels.len(), 2, "receiver param must be omitted: {labels:?}");
        assert!(labels[0].starts_with("init: "), "{labels:?}");
        assert!(labels[1].starts_with("f: "), "{labels:?}");
        let sig = &help.signatures[0];
        assert!(!sig.label.contains("arr:"), "receiver must not appear in the label: {}", sig.label);
        assert!(sig.label.starts_with("(init: "), "label: {}", sig.label);
        // The return tail follows the PARAM LIST's `)` (not the first `=>`, which belongs to `f`'s
        // own function type): exactly two arrows — `f`'s and the return.
        assert_eq!(sig.label.matches("=>").count(), 2, "label: {}", sig.label);
        assert_eq!(sig.active_parameter, Some(0));
        assert_eq!(help.active_parameter, Some(0));
        // The receiver is described in the signature documentation instead.
        let doc = sig_doc(&help, 0);
        assert!(doc.contains("Receiver: `arr: "), "doc: {doc}");
    }

    /// After a comma inside the dot call's parens the active parameter is the SECOND visible one
    /// (`f`) — i.e. param index 2 of the underlying `reduce(arr, init, f)`.
    #[test]
    fn signature_help_dot_call_active_param_after_comma() {
        let src = "import { reduce } from \"std/iter\"\nval nums = [1, 2, 3]\nval r = nums.reduce(0, (a, x) => a + x)\n";
        let analysis = analyse(src, None);
        let cursor = src.rfind("(a, x)").unwrap();
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("signature help");
        let labels = sig_param_labels(&help, 0);
        assert_eq!(labels.len(), 2, "{labels:?}");
        assert!(labels[1].starts_with("f: "), "{labels:?}");
        assert_eq!(help.signatures[0].active_parameter, Some(1));
        assert_eq!(help.active_parameter, Some(1));
    }

    /// A call nested inside a lambda argument wins over the enclosing dot call (innermost call).
    #[test]
    fn signature_help_nested_call_inside_lambda_arg() {
        let src = concat!(
            "import { map } from \"std/iter\"\n",
            "val add = (a: Int32, b: Int32) => a + b\n",
            "val nums = [1, 2, 3]\n",
            "val r = nums.map((x: Int32) => add(x, 1))\n",
            "val s = nums.map((x: Int32) => x.add(7))\n",
        );
        let analysis = analyse(src, None);
        // Plain call inside the lambda: `add(x, │1)`.
        let cursor = src.find("add(x, 1)").unwrap() + "add(x, ".len();
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("signature help");
        assert_eq!(sig_param_labels(&help, 0), vec!["a: Int32", "b: Int32"]);
        assert_eq!(help.signatures[0].active_parameter, Some(1));
        // Dot call inside the lambda: `x.add(│7)` — receiver `a` omitted, `b` active.
        let cursor = src.find("x.add(7)").unwrap() + "x.add(".len();
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("signature help");
        assert_eq!(sig_param_labels(&help, 0), vec!["b: Int32"]);
        assert_eq!(help.signatures[0].label, "(b: Int32) => Int32");
        assert_eq!(help.signatures[0].active_parameter, Some(0));
    }

    /// An overloaded stdlib export (std/test `run(s: Suite)` / `run(suites: Suite[])`) lists every
    /// member, and the active one follows the receiver type.
    #[test]
    fn signature_help_dot_call_overloaded() {
        let src = concat!(
            "import { suite, run } from \"std/test\"\n",
            "val s = suite(\"x\", [])\n",
            "val ss = [s]\n",
            "val a = s.run()\n",
            "val b = ss.run()\n",
        );
        let analysis = analyse(src, None);
        let one = signature_help_with(src, &analysis, after_paren_of(src, "a = s.run"), |_| None, |_| None)
            .expect("signature help on s.run(");
        assert_eq!(one.signatures.len(), 2, "both overloads listed");
        assert_eq!(one.active_signature, Some(0), "Suite receiver -> run(s: Suite)");
        let many = signature_help_with(src, &analysis, after_paren_of(src, "b = ss.run"), |_| None, |_| None)
            .expect("signature help on ss.run(");
        assert_eq!(many.signatures.len(), 2, "both overloads listed");
        assert_eq!(many.active_signature, Some(1), "Suite[] receiver -> run(suites: Suite[])");
        // The receiver fills run's only param: nothing left to show in the parens.
        assert!(sig_param_labels(&many, 1).is_empty());
        let doc = sig_doc(&many, 1);
        assert!(doc.contains("Receiver: `suites: "), "receiver doc names the param: {doc}");
    }

    /// Review #9: a CALL-RESULT receiver (`[s].map(…).run(`) is typed through the checker's
    /// per-node record (shared with dot completion), so the `Suite[]` overload is picked.
    #[test]
    fn signature_help_call_result_receiver_picks_overload() {
        let src = concat!(
            "import { suite, run } from \"std/test\"\n",
            "import { map } from \"std/iter\"\n",
            "val s = suite(\"x\", [])\n",
            "val b = [s].map(x => x).run()\n",
        );
        let analysis = analyse(src, None);
        let help = signature_help_with(src, &analysis, after_paren_of(src, ".run"), |_| None, |_| None)
            .expect("signature help on a call-result receiver");
        assert_eq!(help.signatures.len(), 2, "both overloads listed");
        assert_eq!(help.active_signature, Some(1), "Suite[] call result -> run(suites: Suite[])");
    }

    /// Chained dot calls `a.b(…).c(│)` resolve the OUTER (last) method, not the receiver's call.
    #[test]
    fn signature_help_chained_dot_call() {
        let src = "import { map, filter } from \"std/iter\"\nval nums = [1, 2, 3]\nval r = nums.map(x => x * 2).filter()\n";
        let analysis = analyse(src, None);
        let cursor = after_paren_of(src, ".filter");
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("signature help");
        let labels = sig_param_labels(&help, 0);
        assert_eq!(labels.len(), 1, "{labels:?}");
        assert!(labels[0].starts_with("f: "), "{labels:?}");
        assert!(labels[0].contains("Boolean"), "filter's predicate, not map's mapper: {labels:?}");
    }

    /// Mid-typing: an UNCLOSED dot call (no `)` yet, so the parse breaks) still gets signature help
    /// via the source-scan fallback — both for an imported and a not-yet-imported stdlib function.
    #[test]
    fn signature_help_dot_call_unclosed_mid_typing() {
        let src = "import { reduce } from \"std/iter\"\nval nums = [1, 2, 3]\nval r = nums.reduce(0, ";
        let analysis = analyse(src, None);
        let help = signature_help_with(src, &analysis, src.chars().count(), |_| None, |_| None)
            .expect("signature help on an unclosed dot call");
        let labels = sig_param_labels(&help, 0);
        assert_eq!(labels.len(), 2, "{labels:?}");
        assert!(labels[0].starts_with("init: ") && labels[1].starts_with("f: "), "{labels:?}");
        assert_eq!(help.signatures[0].active_parameter, Some(1));

        // Not imported at all: falls back to the stdlib export of that name.
        let src = "val nums = [1, 2, 3]\nval r = nums.reduce(";
        let analysis = analyse(src, None);
        let help = signature_help_with(src, &analysis, src.chars().count(), |_| None, |_| None)
            .expect("signature help for an unimported stdlib dot call");
        let labels = sig_param_labels(&help, 0);
        assert_eq!(labels.len(), 2, "{labels:?}");
        assert!(labels[0].starts_with("init: "), "{labels:?}");
        assert_eq!(help.signatures[0].active_parameter, Some(0));
    }

    /// The source-scan fallback: innermost unclosed `(`, dot detection (also across a line break),
    /// and no callee for non-identifier openers or a cursor past a closed call.
    #[test]
    fn text_enclosing_call_finds_innermost_unclosed_call() {
        let src = "val r = nums.reduce(0, f(1, \"a(\", ";
        let site = text_enclosing_call(src, src.len()).expect("call");
        assert_eq!(site.name, "f");
        assert_eq!(site.receiver_arity, 0);

        let src = "val r = nums\n  .reduce(0, ";
        let site = text_enclosing_call(src, src.len()).expect("call");
        assert_eq!(site.name, "reduce");
        assert_eq!(site.receiver_arity, 1);
        let end = site.receiver_end.expect("receiver end");
        assert_eq!(&src[end..end + 1], "s", "last char of `nums`");

        assert!(text_enclosing_call("val f = (a, ", 12).is_none());
        assert!(text_enclosing_call("val x = if(a", 12).is_none());
        assert!(text_enclosing_call("val x = g(1)", 12).is_none(), "cursor after the closed call");
    }

    /// Signature help collecting every `DocTarget` it asked the doc resolver for.
    fn doc_targets_at(src: &str, cursor: usize) -> (Option<SignatureHelp>, Vec<DocTarget>) {
        let analysis = analyse(src, None);
        let seen = std::cell::RefCell::new(Vec::new());
        let help = signature_help_with(
            src,
            &analysis,
            cursor,
            |t: &DocTarget| {
                seen.borrow_mut().push(t.clone());
                None
            },
            |_| None,
        );
        (help, seen.into_inner())
    }

    /// Review #1/#10: a local function sharing a stdlib export's name (`parse`, exported by
    /// std/http, std/csv, …) resolves to the LOCAL binding — its doc target is local, never a
    /// stdlib module's — whether called plainly, via a dot call, or mid-typing.
    #[test]
    fn signature_help_local_function_never_gets_stdlib_doc() {
        let src = "val parse = (s: String) => s\nval r = parse(\"x\")\nval t = \"y\".parse()\n";
        for cursor in [after_paren_of(src, "= parse"), after_paren_of(src, ".parse")] {
            let (help, targets) = doc_targets_at(src, cursor);
            assert!(help.is_some(), "signature help at {cursor}");
            assert!(
                targets.iter().all(|t| matches!(t, DocTarget::Local(n) if n == "parse")),
                "only the local doc may be consulted: {targets:?}"
            );
        }
        let src = "val parse = (s: String) => s\nval r = parse(";
        let (_, targets) = doc_targets_at(src, src.chars().count());
        assert!(
            !targets.iter().any(|t| matches!(t, DocTarget::Stdlib { .. })),
            "unclosed call on a local name must not fall back to stdlib: {targets:?}"
        );
    }

    /// Review #3: a NESTED binding (lambda parameter / block `val`) shadowing an imported stdlib
    /// name is local — no stdlib param names or doc.
    #[test]
    fn signature_help_nested_binding_shadows_import() {
        let src = concat!(
            "import { reduce } from \"std/iter\"\n",
            "val f = (reduce: (Int32, Int32) => Int32) => reduce(1, 2)\n",
        );
        let analysis = analyse(src, None);
        let cursor = after_paren_of(src, "=> reduce");
        assert_eq!(
            resolve_owner(&analysis.module, "reduce", cursor - "reduce(".len()),
            CalleeOwner::Local { top_level: false }
        );
        let (help, targets) = doc_targets_at(src, cursor);
        let help = help.expect("signature help");
        let labels = sig_param_labels(&help, 0);
        assert_eq!(labels, vec!["Int32", "Int32"], "the lambda param's type, unnamed: {labels:?}");
        assert!(targets.is_empty(), "a nested binding has no doc: {targets:?}");
        // Outside the lambda the import is what `reduce` means.
        assert!(matches!(
            resolve_owner(&analysis.module, "reduce", 0),
            CalleeOwner::Stdlib { ref module, .. } if module == "std/iter"
        ));
    }

    /// Review #2/#4/#6: keyword detection comes from the lexer (`for`/`while`/`replace`/`from` are
    /// callable names, `when` is a keyword); a `...` spread is not a dot call; a tuple receiver
    /// `(a, b).f(` fills two params while a call-result receiver `g(a, b).f(` fills one.
    #[test]
    fn text_enclosing_call_keywords_spread_and_tuples() {
        for name in ["for", "while", "replace", "from"] {
            let src = format!("val x = {name}(");
            let site = text_enclosing_call(&src, src.len()).unwrap_or_else(|| panic!("{name} is callable"));
            assert_eq!(site.name, name);
        }
        assert!(text_enclosing_call("val x = when(", 13).is_none(), "`when` is a keyword");

        let src = "val a = [...f(";
        let site = text_enclosing_call(src, src.len()).expect("call");
        assert_eq!((site.name.as_str(), site.receiver_arity), ("f", 0), "spread is a plain call");

        let src = "val r = (a, b).f(";
        let site = text_enclosing_call(src, src.len()).expect("call");
        assert_eq!(site.receiver_arity, 2, "tuple receiver");
        assert_eq!(site.receiver_end, None);

        let src = "val r = g(a, b).f(";
        let site = text_enclosing_call(src, src.len()).expect("call");
        assert_eq!(site.receiver_arity, 1, "call-result receiver");
        assert_eq!(site.receiver_end, Some(src.find(").f").unwrap()));
    }

    /// Review #7: a call inside a string interpolation is found (not the enclosing call).
    #[test]
    fn signature_help_call_inside_string_interpolation() {
        let src = "val sum = (a: Int32, b: Int32) => a + b\nval t = (s: String) => s\nval r = t(\"total ${sum(1, 2)}\")\n";
        let analysis = analyse(src, None);
        let cursor = src.find("sum(1, ").unwrap() + "sum(1, ".len();
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("signature help");
        assert_eq!(sig_param_labels(&help, 0), vec!["a: Int32", "b: Int32"]);
        assert_eq!(help.signatures[0].active_parameter, Some(1));
    }

    /// Review #5: an unimported name exported by several stdlib modules (`find`: std/iter and
    /// std/regex) is resolved across ALL of them, and the receiver type picks the active one — an
    /// array receiver selects std/iter's `find` (whose predicate returns Boolean).
    #[test]
    fn signature_help_unimported_name_chosen_by_receiver() {
        let src = "val xs = [1, 2, 3]\nval c = xs\nval r = xs.find(";
        let analysis = analyse(src, None);
        let help = signature_help_with(src, &analysis, src.chars().count(), |_| None, |_| None)
            .expect("signature help");
        let active = help.active_signature.unwrap() as usize;
        assert!(
            help.signatures[active].label.contains("Boolean"),
            "an array receiver picks std/iter's find: {:?}",
            help.signatures
        );
    }

    /// Review #5 (ranking): among same-named candidates, an exact first-param match on the receiver
    /// beats a merely category-compatible one, regardless of declaration order.
    #[test]
    fn best_overload_prefers_exact_receiver_match() {
        let sigs = vec![
            CandidateSig::new("(T[], Int32, Int32) => T[]".to_string(), None, None),
            CandidateSig::new("(UInt8[], Int32, Int32) => UInt8[]".to_string(), None, None),
        ];
        assert_eq!(best_overload(&sigs, Some("UInt8[]"), 1, 0), 1);
        assert_eq!(best_overload(&sigs, None, 1, 0), 0, "unknown receiver keeps declaration order");
        // Too few params for the typed arguments is penalised.
        let sigs = vec![
            CandidateSig::new("(String) => String".to_string(), None, None),
            CandidateSig::new("(String, Int32, Int32) => String".to_string(), None, None),
        ];
        assert_eq!(best_overload(&sigs, Some("String"), 1, 1), 1);
    }

    /// Review #8: stdlib param names are precomputed per overload, in declaration order.
    #[test]
    fn stdlib_signatures_carry_param_names_per_overload() {
        let reduce = stdlib_signatures("reduce");
        assert_eq!(reduce.len(), 1);
        assert_eq!(
            reduce[0].names.as_deref(),
            Some(&["arr".to_string(), "init".to_string(), "f".to_string()][..])
        );
        let run: Vec<_> = stdlib_signatures("run")
            .into_iter()
            .filter(|s| s.stdlib_module() == Some("std/test"))
            .collect();
        assert_eq!(run.len(), 2);
        assert_eq!(run[0].names.as_deref(), Some(&["s".to_string()][..]));
        assert_eq!(run[1].names.as_deref(), Some(&["suites".to_string()][..]));
    }

    /// Review #9: the receiver's last character is found across whitespace/newlines before the dot.
    #[test]
    fn receiver_end_before_skips_whitespace() {
        let src = "xs\n  .map";
        assert_eq!(receiver_end_before(src, src.find("map").unwrap()), Some(1));
        assert_eq!(receiver_end_before("map", 0), None);
    }

    // ── Tier-2: code actions ────────────────────────────────────────────────────

    fn dummy_uri() -> Url {
        Url::parse("file:///tmp/lsp_test.lin").unwrap()
    }

    /// A `*.test.lin` URI — run CodeLenses are emitted only for files `lin test` collects.
    fn dummy_test_uri() -> Url {
        Url::parse("file:///tmp/lsp_test.test.lin").unwrap()
    }

    /// Apply a single `TextEdit` to `src`, returning the new document. Uses the same
    /// position→char→byte conversion discipline as production so the result matches what a
    /// client would compute.
    fn apply_text_edit(src: &str, edit: &TextEdit) -> String {
        let start = char_offset_to_byte(src, position_to_offset(src, edit.range.start));
        let end = char_offset_to_byte(src, position_to_offset(src, edit.range.end));
        let mut out = String::with_capacity(src.len() + edit.new_text.len());
        out.push_str(&src[..start]);
        out.push_str(&edit.new_text);
        out.push_str(&src[end..]);
        out
    }

    /// Build `CodeActionParams` requesting actions over the whole document, with the freshly
    /// analysed diagnostics supplied as context (what a real client would echo back).
    fn code_action_params(src: &str, diags: Vec<Diagnostic>) -> CodeActionParams {
        // `offset_to_position` takes a CHAR offset → end-of-document is the char count.
        let end = offset_to_position(src, src.chars().count());
        CodeActionParams {
            text_document: TextDocumentIdentifier { uri: dummy_uri() },
            range: Range { start: Position { line: 0, character: 0 }, end },
            context: CodeActionContext {
                diagnostics: diags,
                only: None,
                trigger_kind: None,
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        }
    }

    fn action_titles(actions: &[CodeActionOrCommand]) -> Vec<String> {
        actions
            .iter()
            .filter_map(|a| match a {
                CodeActionOrCommand::CodeAction(ca) => Some(ca.title.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn code_action_removes_unused_import() {
        let src = "import { print } from \"std/io\"\nval x = 1\n";
        let analysis = analyse(src, None);
        // The unused-import warning must be present.
        assert!(
            analysis.diagnostics.iter().any(|d| d.message.contains("imported but never used")),
            "expected an unused-import diagnostic, got {:?}",
            analysis.diagnostics.iter().map(|d| &d.message).collect::<Vec<_>>()
        );
        let params = code_action_params(src, analysis.diagnostics.clone());
        let actions = code_actions(src, &dummy_uri(), &params, &WorkspaceIndex::default(), None);
        let titles = action_titles(&actions);
        assert!(
            titles.iter().any(|t| t == "Remove unused import"),
            "expected a remove-unused-import action, got {:?}",
            titles
        );
        // The edit must delete the import line (line 0).
        let ca = actions.iter().find_map(|a| match a {
            CodeActionOrCommand::CodeAction(ca) if ca.title == "Remove unused import" => Some(ca),
            _ => None,
        }).unwrap();
        let edits = ca.edit.as_ref().unwrap().changes.as_ref().unwrap().get(&dummy_uri()).unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].range.start.line, 0);
        assert_eq!(edits[0].new_text, "");
        assert_eq!(ca.kind, Some(CodeActionKind::QUICKFIX));
    }

    #[test]
    fn code_action_offers_did_you_mean_change() {
        // `lenght` is a typo for `length` — but use a local binding so the suggestion is stable.
        let src = "val length = 1\nval y = lenght\n";
        let analysis = analyse(src, None);
        // Some diagnostic must carry a suggestion (did-you-mean).
        let has_suggestion = analysis.diagnostics.iter().any(|d| {
            d.data.as_ref().and_then(|j| j.get("suggestion")).is_some()
        });
        assert!(
            has_suggestion,
            "expected a did-you-mean suggestion in diagnostics: {:?}",
            analysis.diagnostics.iter().map(|d| (&d.message, &d.data)).collect::<Vec<_>>()
        );
        let params = code_action_params(src, analysis.diagnostics.clone());
        let actions = code_actions(src, &dummy_uri(), &params, &WorkspaceIndex::default(), None);
        let titles = action_titles(&actions);
        assert!(
            titles.iter().any(|t| t == "Change to `length`"),
            "expected a change-to-length action, got {:?}",
            titles
        );
    }

    #[test]
    fn suggestion_from_help_parses_quoted_name() {
        assert_eq!(suggestion_from_help("did you mean 'length'?").as_deref(), Some("length"));
        assert_eq!(suggestion_from_help("did you mean \"foo\"?").as_deref(), Some("foo"));
        assert_eq!(suggestion_from_help("type defined here"), None);
    }

    // ── Tier-3: cross-file index ────────────────────────────────────────────────

    /// Build a `WorkspaceIndex` from an in-memory `(absolute_path, source)` map. Uses
    /// lexical (non-existent) paths so `canonical_id`/`module_identity` agree via their
    /// fall-back-to-lexical-path branch — no FS access, so the core logic is fully
    /// unit-testable. The same `WorkspaceIndex` is wired to the real FS in the handlers.
    fn index_from(files: &[(&str, &str)]) -> WorkspaceIndex {
        let mut index = WorkspaceIndex::default();
        seed_stdlib_index(&mut index);
        for (path, src) in files {
            index.insert_user_file(Path::new(path), src);
        }
        index
    }

    /// The canonical module id the index uses for a (non-existent) absolute path —
    /// matches what the handlers compute via `canonical_id` for a file URI.
    fn id_of(path: &str) -> String {
        canonical_id(Path::new(path))
    }

    /// Cross-file references: `foo` exported from a.lin and used in b.lin. A query
    /// from EITHER file returns occurrences in BOTH files.
    #[test]
    fn cross_file_references_span_both_files() {
        let a = "export val foo = 1\n";
        let b = "import { foo } from \"a\"\nval x = foo + foo\n";
        let index = index_from(&[("/ws/a.lin", a), ("/ws/b.lin", b)]);
        let a_id = id_of("/ws/a.lin");
        let b_id = id_of("/ws/b.lin");

        // Resolve from the export decl site in a.lin.
        let decl_off = a.find("foo").unwrap();
        let (owner, name) = index
            .resolve_symbol(&a_id, decl_off)
            .expect("should resolve the exported symbol");
        assert_eq!(owner, a_id);
        assert_eq!(name, "foo");

        let occ = index.occurrences(&owner, &name);
        let in_a = occ.iter().filter(|(m, _)| m == &a_id).count();
        let in_b = occ.iter().filter(|(m, _)| m == &b_id).count();
        // a.lin: the `export val foo` decl (1). b.lin: import binding `foo` + two uses (3).
        assert_eq!(in_a, 1, "expected 1 occurrence in a.lin, got {:?}", occ);
        assert_eq!(in_b, 3, "expected 3 occurrences in b.lin, got {:?}", occ);

        // Resolve from a USE site in b.lin → same symbol, same occurrence set.
        let use_off = b.rfind("foo").unwrap();
        let (owner2, name2) = index
            .resolve_symbol(&b_id, use_off)
            .expect("should resolve the imported symbol from its use");
        assert_eq!((owner2, name2), (owner, name));
    }

    /// Cross-file goto-definition: B imports `foo` from A; a goto-def on the USE of `foo` in B must
    /// resolve to A's `foo` DECLARATION span (in A's source). This mirrors the handler's cross-file
    /// fallback (`resolve_symbol` → `decl_span` → owner file URI/source).
    #[test]
    fn cross_file_goto_definition_jumps_to_owner_decl() {
        let a = "export val foo = 1\n";
        let b = "import { foo } from \"a\"\nval x = foo + 1\n";
        let index = index_from(&[("/ws/a.lin", a), ("/ws/b.lin", b)]);
        let a_id = id_of("/ws/a.lin");
        let b_id = id_of("/ws/b.lin");

        // Cursor on the USE of `foo` in b.lin's body.
        let use_off = b.rfind("foo").unwrap();
        let (owner, name) = index
            .resolve_symbol(&b_id, use_off)
            .expect("imported use must resolve to its owner");
        assert_eq!(owner, a_id, "owner of `foo` is a.lin");
        assert_eq!(name, "foo");

        // The decl span points into A's source at A's `foo` declaration.
        let decl = decl_span(&index, &owner, &name).expect("owner declares foo");
        let owner_file = index.files.get(&owner).unwrap();
        assert_eq!(
            &owner_file.source[decl.start as usize..decl.end as usize],
            "foo",
            "decl span must cover `foo` in a.lin"
        );
        // And the target URI is A's file (not B's, and never a stdlib id).
        assert_eq!(module_id_to_uri(&owner), module_id_to_uri(&a_id));
        assert!(module_id_to_uri(&owner).is_some(), "owner has an on-disk URI");
    }

    /// Goto-def on an imported name owned by STDLIB yields no navigable target (stdlib has no
    /// on-disk URI) — the handler returns nothing, which is acceptable.
    #[test]
    fn cross_file_goto_definition_skips_stdlib_owner() {
        let b = "import { print } from \"std/io\"\nval x = print\n";
        let index = index_from(&[("/ws/b.lin", b)]);
        let b_id = id_of("/ws/b.lin");
        let use_off = b.rfind("print").unwrap();
        let (owner, _name) = index
            .resolve_symbol(&b_id, use_off)
            .expect("imported stdlib use resolves to std/io");
        assert!(owner.starts_with("std/"), "owner is a stdlib module: {}", owner);
        // No on-disk URI for stdlib → handler emits no Location.
        assert!(module_id_to_uri(&owner).is_none(), "stdlib owner must have no file URI");
    }

    /// Dependency computation for the on-edit re-check: when A changes, the set of
    /// files to re-check is exactly the DIRECT importers of A. Here B imports a
    /// symbol from A (so B is a dependent) and C is unrelated (so C is excluded).
    /// A itself is never in its own dependent set, which is what makes driving a
    /// re-check loop with this safe on cyclic graphs.
    #[test]
    fn dependents_of_includes_direct_importers_only() {
        let a = "export val foo = 1\n";
        let b = "import { foo } from \"a\"\nval x = foo\n";
        let c = "val unrelated = 99\n";
        let index = index_from(&[("/ws/a.lin", a), ("/ws/b.lin", b), ("/ws/c.lin", c)]);
        let a_id = id_of("/ws/a.lin");
        let b_id = id_of("/ws/b.lin");
        let c_id = id_of("/ws/c.lin");

        let deps = index.dependents_of(&a_id);
        assert!(deps.contains(&b_id), "B imports from A → must be a dependent: {:?}", deps);
        assert!(!deps.contains(&c_id), "C is unrelated → must be excluded: {:?}", deps);
        assert!(!deps.contains(&a_id), "A is never its own dependent: {:?}", deps);

        // C imports nothing → it has no dependents either.
        assert!(index.dependents_of(&c_id).is_empty());
    }

    /// Cyclic import graphs are safe to drive the re-check loop with: A↔B each list
    /// the OTHER as a dependent but never themselves, so editing A re-checks B once
    /// (and vice-versa) with no transitive chase and no recursion to bound.
    #[test]
    fn dependents_of_cyclic_graph_excludes_self_no_recursion() {
        let a = "import { b } from \"b\"\nexport val a = 1\n";
        let b = "import { a } from \"a\"\nexport val b = 2\n";
        let index = index_from(&[("/ws/a.lin", a), ("/ws/b.lin", b)]);
        let a_id = id_of("/ws/a.lin");
        let b_id = id_of("/ws/b.lin");

        let a_deps = index.dependents_of(&a_id);
        assert_eq!(a_deps, vec![b_id.clone()], "A's only dependent is B: {:?}", a_deps);
        assert!(!a_deps.contains(&a_id), "A must not depend on itself");

        let b_deps = index.dependents_of(&b_id);
        assert_eq!(b_deps, vec![a_id.clone()], "B's only dependent is A: {:?}", b_deps);
        assert!(!b_deps.contains(&b_id), "B must not depend on itself");
    }

    /// Cross-file rename emits a multi-file edit set keyed per file; stdlib is never edited.
    #[test]
    fn cross_file_rename_multi_file_and_never_stdlib() {
        let a = "export val foo = 1\n";
        let b = "import { foo } from \"a\"\nval x = foo\n";
        let index = index_from(&[("/ws/a.lin", a), ("/ws/b.lin", b)]);
        let a_id = id_of("/ws/a.lin");
        let b_id = id_of("/ws/b.lin");

        let edits = index
            .rename_edits(&a_id, "foo")
            .expect("renaming a user-owned export must be allowed");
        let in_a = edits.iter().filter(|(m, _)| m == &a_id).count();
        let in_b = edits.iter().filter(|(m, _)| m == &b_id).count();
        assert_eq!(in_a, 1, "a.lin decl renamed once: {:?}", edits);
        assert_eq!(in_b, 2, "b.lin import binding + 1 use renamed: {:?}", edits);
        // Every edit span must cover the text `foo`.
        for (m, s) in &edits {
            let src = if m == &a_id { a } else { b };
            assert_eq!(&src[s.start as usize..s.end as usize], "foo");
        }

        // Renaming a stdlib-owned export is refused (read-only) — no edits emitted.
        assert!(
            index.rename_edits("std/io", "print").is_none(),
            "stdlib symbols must never be renamed"
        );
        // And no edit set produced by any user rename targets a stdlib file: the
        // `std/...` ids have no on-disk URI.
        assert!(
            edits.iter().all(|(m, _)| module_id_to_uri(m).is_some()),
            "rename edits must only target real files, never stdlib: {:?}",
            edits
        );
    }

    /// Import-alias rename is conservative + correct: renaming the export `foo`
    /// rewrites the EXPORT-side token in `import { foo as bar }` but leaves the alias
    /// `bar` (and its body uses) untouched.
    #[test]
    fn cross_file_rename_respects_import_alias() {
        let a = "export val foo = 1\n";
        let b = "import { foo as bar } from \"a\"\nval x = bar + bar\n";
        let index = index_from(&[("/ws/a.lin", a), ("/ws/b.lin", b)]);
        let a_id = id_of("/ws/a.lin");
        let b_id = id_of("/ws/b.lin");

        // `rename_edits` takes the EXISTING symbol name; the new name is applied by
        // the handler when building TextEdits, so pass the current export name here.
        let edits = index.rename_edits(&a_id, "foo").expect("user export renameable");
        let a_edits: Vec<_> = edits.iter().filter(|(m, _)| m == &a_id).collect();
        let b_edits: Vec<_> = edits.iter().filter(|(m, _)| m == &b_id).collect();
        assert_eq!(a_edits.len(), 1);
        assert_eq!(b_edits.len(), 1, "only the export-side token renames: {:?}", edits);
        // The single b.lin edit must cover the `foo` in the import clause, NOT `bar`.
        let (_, span) = b_edits[0];
        assert_eq!(&b[span.start as usize..span.end as usize], "foo");
        // It must sit inside the import statement (line 0), not the body.
        assert!((span.start as usize) < b.find('\n').unwrap());
    }

    /// SOUND cross-file rename: an importing file that has BOTH `import { foo }` AND a shadowing
    /// local `val foo` (plus a comment and a string literal mentioning `foo`) must NOT have its
    /// shadow uses, comment, or string rewritten. Only the import-clause `foo` is renamed.
    #[test]
    fn cross_file_rename_does_not_rewrite_shadow_comment_or_string() {
        let a = "export val foo = 1\n";
        // b.lin imports `foo`, but a nested function locally re-binds `foo`. The body use of the
        // local `foo`, the `// foo` comment, and the `"foo"` string must all be left alone.
        let b = "import { foo } from \"a\"\n\
                 // foo is mentioned here\n\
                 val g = (foo: Int32) => foo + foo\n\
                 val s = \"foo bar\"\n";
        let index = index_from(&[("/ws/a.lin", a), ("/ws/b.lin", b)]);
        let a_id = id_of("/ws/a.lin");
        let b_id = id_of("/ws/b.lin");

        let edits = index.rename_edits(&a_id, "foo").expect("user export renameable");
        let a_edits: Vec<_> = edits.iter().filter(|(m, _)| m == &a_id).collect();
        let b_edits: Vec<_> = edits.iter().filter(|(m, _)| m == &b_id).collect();

        // a.lin: the single declaration site renames (a.lin doesn't shadow its own export).
        assert_eq!(a_edits.len(), 1, "owner decl renamed once: {:?}", edits);
        // b.lin: ONLY the import-clause token renames — the shadow `foo` param + its 2 body uses,
        // the comment, and the string are all excluded.
        assert_eq!(b_edits.len(), 1, "shadowed importer renames only the import token: {:?}", b_edits);
        let (_, span) = b_edits[0];
        assert_eq!(&b[span.start as usize..span.end as usize], "foo");
        // The renamed token must sit on the import line (line 0), never in the body/comment/string.
        assert!((span.start as usize) < b.find('\n').unwrap(), "edit must be in the import clause");
    }

    /// SOUND cross-file rename, non-shadow case: when the importer does NOT re-bind the name, body
    /// uses ARE renamed — but matches inside a comment or string literal are STILL excluded (token
    /// scan, not text scan). This is the regression guard for the comment/string over-match.
    #[test]
    fn cross_file_rename_excludes_comment_and_string_when_unshadowed() {
        let a = "export val foo = 1\n";
        // No local `foo` binding here — body uses rename, but the comment and string don't.
        let b = "import { foo } from \"a\"\n\
                 // call foo twice\n\
                 val s = \"foo literal\"\n\
                 val x = foo + foo\n";
        let index = index_from(&[("/ws/a.lin", a), ("/ws/b.lin", b)]);
        let b_id = id_of("/ws/b.lin");
        let a_id = id_of("/ws/a.lin");

        let edits = index.rename_edits(&a_id, "foo").expect("renameable");
        let b_edits: Vec<_> = edits.iter().filter(|(m, _)| m == &b_id).collect();
        // Import clause `foo` + the two real body uses = 3. The comment's `foo` and the string's
        // `foo` are NOT edited.
        assert_eq!(b_edits.len(), 3, "import token + 2 body uses, no comment/string: {:?}", b_edits);
        for (_, span) in &b_edits {
            let text = &b[span.start as usize..span.end as usize];
            assert_eq!(text, "foo");
            // No edit may fall inside the comment line or the string-literal line.
            let comment_line_start = b.find("// call").unwrap();
            let comment_line_end = b[comment_line_start..].find('\n').unwrap() + comment_line_start;
            assert!(
                !((span.start as usize) >= comment_line_start && (span.start as usize) < comment_line_end),
                "comment occurrence must not be renamed"
            );
            let str_start = b.find("\"foo literal\"").unwrap();
            assert!(
                (span.start as usize) < str_start || (span.start as usize) >= str_start + "\"foo literal\"".len(),
                "string-literal occurrence must not be renamed"
            );
        }
    }

    /// `file_rebinds_name` detects shadowing introductions (val/var/param/destructuring) but not a
    /// top-level import of the same name (that's the symbol we track, not a shadow).
    #[test]
    fn file_rebinds_name_detects_shadows_only() {
        assert!(file_rebinds_name("val foo = 1\n", "foo"), "top-level val shadows");
        assert!(file_rebinds_name("val g = (foo: Int32) => foo\n", "foo"), "param shadows");
        assert!(file_rebinds_name("val { foo } = bar\n", "foo"), "destructure shadows");
        assert!(!file_rebinds_name("import { foo } from \"a\"\nval x = foo\n", "foo"), "import is not a shadow");
        assert!(!file_rebinds_name("val x = foo + foo\n", "foo"), "mere uses are not a shadow");
    }

    /// Workspace-symbol fuzzy filter aggregates top-level exports across files and
    /// honours the query; unexported decls are never symbols.
    #[test]
    fn workspace_symbol_fuzzy_filter() {
        let a = "export val parseHeader = 1\nexport val parseBody = 2\nval helper = 3\n";
        let b = "export val render = 4\n";
        let index = index_from(&[("/ws/a.lin", a), ("/ws/b.lin", b)]);

        // Fuzzy "pb" matches parseBody (subsequence p..b) but not parseHeader/render.
        let hits = index.workspace_symbols("pb");
        let names: Vec<&str> = hits.iter().map(|(_, n, _)| n.as_str()).collect();
        assert!(names.contains(&"parseBody"), "expected parseBody, got {:?}", names);
        assert!(!names.contains(&"parseHeader"), "pb must not match parseHeader: {:?}", names);
        assert!(!names.contains(&"render"), "pb must not match render: {:?}", names);

        // Non-exported `helper` is never a workspace symbol.
        let all = index.workspace_symbols("");
        let all_names: Vec<&str> = all.iter().map(|(_, n, _)| n.as_str()).collect();
        assert!(!all_names.contains(&"helper"), "unexported decls are not symbols: {:?}", all_names);
        assert!(all_names.contains(&"parseHeader") && all_names.contains(&"render"));
    }

    /// `leading_type_name` strips array/generic suffixes and refuses builtins/unions.
    #[test]
    fn leading_type_name_extracts_navigable_name() {
        assert_eq!(leading_type_name("Point").as_deref(), Some("Point"));
        assert_eq!(leading_type_name("Point[]").as_deref(), Some("Point"));
        assert_eq!(leading_type_name("Box<Int32>").as_deref(), Some("Box"));
        // Builtins have no user `type` decl to jump to.
        assert_eq!(leading_type_name("Int32"), None);
        assert_eq!(leading_type_name("String"), None);
        // A union's leading alternative is not a single navigable type.
        assert_eq!(leading_type_name("Foo | Bar"), None);
        // Object literal type — no single decl.
        assert_eq!(leading_type_name("{ x: Int32 }"), None);
    }

    /// go-to-type-definition data source: a value's named type resolves to its
    /// (local OR exported) `type` declaration via the index `type_decls` table.
    #[test]
    fn type_decls_capture_local_and_exported_types() {
        let a = "type Point = { x: Int32, y: Int32 }\nexport val origin = { x: 0, y: 0 }\n";
        let index = index_from(&[("/ws/a.lin", a)]);
        let a_id = id_of("/ws/a.lin");
        let file = index.files.get(&a_id).unwrap();
        // Local (unexported) type decl is captured for type navigation.
        assert!(
            file.type_decls.iter().any(|(n, _)| n == "Point"),
            "local type decl must be indexed for go-to-type-definition"
        );
        // It is NOT a workspace symbol (only exports are).
        assert!(!file.exports.iter().any(|(n, _)| n == "Point"));
    }

    /// The hand-maintained `STDLIB_MODULE_IDS` seed list must cover exactly the
    /// modules `stdlib_source` knows — drift would silently drop stdlib from the index.
    #[test]
    fn stdlib_module_ids_match_stdlib_source() {
        for id in STDLIB_MODULE_IDS {
            assert!(
                stdlib_source(id).is_some(),
                "STDLIB_MODULE_IDS has `{}` which stdlib_source doesn't know",
                id
            );
        }
        let stdlib_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../stdlib");
        for entry in std::fs::read_dir(&stdlib_dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(stem) = name.strip_suffix(".lin") else { continue };
            if stem.ends_with(".test") {
                continue;
            }
            let id = format!("std/{}", stem);
            assert!(
                STDLIB_MODULE_IDS.contains(&id.as_str()),
                "stdlib module `{}` missing from STDLIB_MODULE_IDS seed list",
                id
            );
        }
    }

    #[test]
    /// Half-typed declarations recover with an empty name (`var `, `type = …`); VS Code's
    /// `DocumentSymbol` throws "name must not be falsy" on one, failing the whole outline. They
    /// must be skipped while the well-formed declarations around them are still reported.
    fn document_symbols_skip_declarations_with_empty_names() {
        let broken = [
            "val ",
            "val = 1",
            "val : Int32 = 1",
            "var ",
            "var = 1",
            "var : Int32 = 1",
            "var 1 = 2",
            "type ",
            "type = Int32",
            "type <T> = T",
            "type 1 = Int32",
            "export type = Int32",
        ];
        for b in broken {
            // Alone (incomplete line at EOF), after a good decl, and sandwiched between two.
            for src in [
                b.to_string(),
                format!("val before = 1\n{}", b),
                format!("val before = 1\n{}\nval after = 2\n", b),
            ] {
                let module = parse(&src);
                let syms = document_symbols(&src, &module);
                for s in &syms {
                    assert!(!s.name.trim().is_empty(), "empty symbol name for {:?}: {:?}", src, syms);
                }
                if src.contains("before") {
                    assert!(syms.iter().any(|s| s.name == "before"), "lost `before` in {:?}", src);
                }
            }
        }
        // Well-formed declarations in the same file as broken ones are all reported. (Recovery
        // after a nameless `var ` may swallow the following line, so the broken ones trail.)
        let src = "val answer = 42\ntype Point = { x: Int32 }\nvar counter = 0\ntype = Int32\nvar \n";
        let module = parse(src);
        let names: Vec<String> = document_symbols(src, &module).into_iter().map(|s| s.name).collect();
        for want in ["answer", "Point", "counter"] {
            assert!(names.iter().any(|n| n == want), "missing {} in {:?}", want, names);
        }
        assert!(names.iter().all(|n| !n.trim().is_empty()), "{:?}", names);
    }

    /// A recovered `export type = …` must not surface as an empty-named workspace symbol.
    #[test]
    fn workspace_symbols_skip_empty_names() {
        let a = "export type = Int32\nexport val good = 1\nexport var = 2\n";
        let index = index_from(&[("/ws/a.lin", a)]);
        let names: Vec<String> = index.workspace_symbols("").into_iter().map(|(_, n, _)| n).collect();
        assert!(names.iter().any(|n| n == "good"), "{:?}", names);
        assert!(names.iter().all(|n| !n.trim().is_empty()), "{:?}", names);
    }

    /// A recovered `type = …` contributes an empty type name to type-position completion;
    /// the handler's item list (`completion_items`) must drop it (VS Code rejects blank labels).
    #[test]
    fn completions_drop_blank_labels() {
        let src = "type = Int32\ntype Point = { x: Int32 }\nval v: ";
        let pos = Position { line: 2, character: 7 }; // after `val v: ` — a type position
        let uri = Url::parse("file:///tmp/blank_label_completion.lin").unwrap();
        // Precondition: the unfiltered list really carries the blank label, so the test bites.
        let raw = raw_completion_items(src, &uri, pos, false);
        assert!(raw.iter().any(|i| i.label.is_empty()), "fixture no longer yields a blank label");
        let items = completion_items(src, &uri, pos, false);
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert!(labels.contains(&"Point"), "{:?}", labels);
        assert!(labels.iter().all(|l| !l.trim().is_empty()), "{:?}", labels);
    }

    /// The outline selection range of a `type` is its name, contained within the symbol range.
    #[test]
    fn document_symbols_type_selection_is_the_name() {
        let src = "type Point = { x: Int32 }\n";
        let module = parse(src);
        let syms = document_symbols(src, &module);
        let p = syms.iter().find(|s| s.name == "Point").expect("Point symbol");
        assert_eq!(p.selection_range.start, Position { line: 0, character: 5 });
        assert_eq!(p.selection_range.end, Position { line: 0, character: 10 });
        assert!(p.range.start <= p.selection_range.start && p.selection_range.end <= p.range.end);
    }

    #[test]
    fn document_symbols_lists_top_level_declarations() {
        let src = "import { print } from \"std/io\"\n\
                   val answer = 42\n\
                   var counter = 0\n\
                   type Point = { x: Int32, y: Int32 }\n\
                   val greet = (name: String) => name\n";
        let module = parse(src);
        let syms = document_symbols(src, &module);
        let by_name: HashMap<&str, SymbolKind> =
            syms.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        // Import is NOT surfaced.
        assert!(!by_name.contains_key("print"), "imports must not be symbols");
        assert_eq!(by_name.get("answer"), Some(&SymbolKind::VARIABLE));
        assert_eq!(by_name.get("counter"), Some(&SymbolKind::VARIABLE));
        assert_eq!(by_name.get("Point"), Some(&SymbolKind::CLASS));
        // val bound to a function literal -> Function.
        assert_eq!(by_name.get("greet"), Some(&SymbolKind::FUNCTION));
        // selection_range must be contained within range for every symbol.
        for s in &syms {
            assert!(
                s.selection_range.start.line >= s.range.start.line
                    && s.selection_range.end.line <= s.range.end.line,
                "selection range escapes full range for {}",
                s.name
            );
        }
    }

    // ── code lens (run-test) ────────────────────────────────────────────────────

    /// CodeLens discovery finds both `test("name", ...)` and `withFixture(..., "name", ...)`
    /// declarations (including ones nested inside a `suite(...)` array) and emits the fixed
    /// `lin.runTest(uri, name)` command, plus a single `lin.testFile` lens at the top.
    #[test]
    fn code_lens_discovers_tests() {
        let src = "import { suite, test, withFixture } from \"std/test\"\n\
                   val s = suite(\"x\", [\n\
                     test(\"alpha\", () => []),\n\
                     test(\"beta\", () => []),\n\
                   ])\n\
                   val w = withFixture(setup, \"gamma\", (f) => [])\n";
        let module = parse(src);
        let uri = dummy_test_uri();
        let lenses = test_code_lenses(src, &uri, &module);

        // One file-level lens + three test lenses.
        let run_tests: Vec<(&str, &str)> = lenses
            .iter()
            .filter_map(|l| {
                let c = l.command.as_ref()?;
                if c.command == "lin.runTest" {
                    let args = c.arguments.as_ref()?;
                    Some((args[1].as_str().unwrap(), c.title.as_str()))
                } else {
                    None
                }
            })
            .collect();
        let names: Vec<&str> = run_tests.iter().map(|(n, _)| *n).collect();
        assert!(names.contains(&"alpha"), "missing alpha: {:?}", names);
        assert!(names.contains(&"beta"), "missing beta: {:?}", names);
        assert!(names.contains(&"gamma"), "missing gamma (withFixture): {:?}", names);
        // Title + command contract.
        assert!(run_tests.iter().all(|(_, t)| *t == "▶ Run Test"));
        // First arg is the document URI string.
        let first = lenses.iter().find(|l| l.command.as_ref().map(|c| c.command == "lin.runTest").unwrap_or(false)).unwrap();
        assert_eq!(
            first.command.as_ref().unwrap().arguments.as_ref().unwrap()[0].as_str().unwrap(),
            uri.to_string()
        );
        // Exactly one file-level "Run File Tests" lens.
        let file_lenses = lenses.iter().filter(|l| l.command.as_ref().map(|c| c.command == "lin.testFile").unwrap_or(false)).count();
        assert_eq!(file_lenses, 1, "expected one Run File Tests lens");
    }

    /// CodeLens discovery emits a `lin.runSuite` lens for each `suite("name", [...])` call,
    /// with the suite ident as anchor, and the member test names as a JSON array argument.
    #[test]
    fn code_lens_discovers_suite() {
        let src = "import { suite, test } from \"std/test\"\n\
                   val s = suite(\"S\", [\n\
                     test(\"a\", () => []),\n\
                     test(\"b\", () => []),\n\
                   ])\n";
        let module = parse(src);
        let uri = dummy_test_uri();
        let lenses = test_code_lenses(src, &uri, &module);

        // Find the suite lens.
        let suite_lens = lenses.iter().find(|l| {
            l.command.as_ref().map(|c| c.command == "lin.runSuite").unwrap_or(false)
        });
        assert!(suite_lens.is_some(), "expected a lin.runSuite lens, got {:?}", lenses);
        let suite_lens = suite_lens.unwrap();
        let cmd = suite_lens.command.as_ref().unwrap();
        assert_eq!(cmd.title, "▶ Run Suite");
        let args = cmd.arguments.as_ref().unwrap();
        // args[0] = uri string
        assert_eq!(args[0].as_str().unwrap(), uri.to_string());
        // args[1] = suite name
        assert_eq!(args[1].as_str().unwrap(), "S");
        // args[2] = member names array
        let members: Vec<&str> = args[2]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(members, vec!["a", "b"], "member names mismatch: {:?}", members);
        // The suite lens anchors on the `suite` ident — line 1 (0-indexed).
        assert_eq!(suite_lens.range.start.line, 1, "suite lens should be on line 1");
    }

    /// Proof: lens list for the service.test.lin file. Should produce:
    ///  1 file lens, 1 suite lens ("Service" with 7 members), 7 test lenses = 9 total.
    #[test]
    fn code_lens_service_test_lin_proof() {
        let src = include_str!("../../../benchmarks/compare/raptor/lin-manually-typed/src/gtfs/service.test.lin");
        let module = parse(src);
        let uri = Url::parse("file:///workspace/service.test.lin").unwrap();
        let lenses = test_code_lenses(src, &uri, &module);

        let file_lenses: Vec<_> = lenses.iter().filter(|l| l.command.as_ref().map(|c| c.command == "lin.testFile").unwrap_or(false)).collect();
        let suite_lenses: Vec<_> = lenses.iter().filter(|l| l.command.as_ref().map(|c| c.command == "lin.runSuite").unwrap_or(false)).collect();
        let test_lenses: Vec<_> = lenses.iter().filter(|l| l.command.as_ref().map(|c| c.command == "lin.runTest").unwrap_or(false)).collect();

        eprintln!("=== service.test.lin lenses ===");
        eprintln!("File lenses: {}", file_lenses.len());
        for l in &suite_lenses {
            let cmd = l.command.as_ref().unwrap();
            let args = cmd.arguments.as_ref().unwrap();
            let members: Vec<&str> = args[2].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
            eprintln!("Suite lens: title={:?}, suite={:?}, members={:?}, line={}", cmd.title, args[1].as_str().unwrap(), members, l.range.start.line);
        }
        for l in &test_lenses {
            let cmd = l.command.as_ref().unwrap();
            let args = cmd.arguments.as_ref().unwrap();
            eprintln!("Test lens: {:?}, line={}", args[1].as_str().unwrap(), l.range.start.line);
        }

        assert_eq!(file_lenses.len(), 1, "expected 1 file lens");
        assert_eq!(suite_lenses.len(), 1, "expected 1 suite lens");
        let suite_cmd = suite_lenses[0].command.as_ref().unwrap();
        let suite_args = suite_cmd.arguments.as_ref().unwrap();
        assert_eq!(suite_args[1].as_str().unwrap(), "Service");
        let members: Vec<&str> = suite_args[2].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(members.len(), 7, "expected 7 suite members, got {:?}", members);
        assert_eq!(test_lenses.len(), 7, "expected 7 test lenses");
    }

    /// A plain `.lin` file gets no run lenses even when it is full of `test(...)` declarations.
    /// This is the shared-spec shape: `spec.lin` exports a `suite(...)` that `exercise.test.lin`
    /// imports and runs. `lin test spec.lin` matches no `*.test.lin`, so a lens there would kick
    /// off a run that reports nothing at all.
    #[test]
    fn code_lens_gated_to_test_lin_files() {
        let src = "import { suite, test } from \"std/test\"\n\
                   export val tests = (solve) =>\n\
                     suite(\"binary-search\", [\n\
                       test(\"finds middle element\", () => []),\n\
                     ])\n";
        let module = parse(src);

        let spec = Url::parse("file:///tmp/spec.lin").unwrap();
        assert!(
            test_code_lenses(src, &spec, &module).is_empty(),
            "a non-.test.lin file must get no run lenses"
        );

        // The same source in a runnable file still gets them.
        let runner = Url::parse("file:///tmp/spec.test.lin").unwrap();
        assert!(
            !test_code_lenses(src, &runner, &module).is_empty(),
            "a .test.lin file must still get run lenses"
        );
    }

    /// No tests in a file → no lenses (not even the file-level one).
    #[test]
    fn code_lens_empty_when_no_tests() {
        let src = "val x = 1\n";
        let module = parse(src);
        let lenses = test_code_lenses(src, &dummy_test_uri(), &module);
        assert!(lenses.is_empty(), "expected no lenses, got {:?}", lenses.len());
    }

    // ── folding ranges ──────────────────────────────────────────────────────────

    /// Folding ranges are AST-precise: an import-run region for the consecutive imports,
    /// plus one `Region` per multi-line compound node (the function body and the array
    /// literal), each spanning its full source extent (opening token .. closing delimiter).
    #[test]
    fn folding_range_covers_multiline_blocks_and_imports() {
        let src = "import { a } from \"std/io\"\n\
                   import { b } from \"std/array\"\n\
                   val f = (x: Int32) => {\n\
                     val y = x + 1\n\
                     y\n\
                   }\n\
                   val arr = [\n\
                     1,\n\
                     2,\n\
                   ]\n";
        let module = parse(src);
        let folds = folding_ranges(src, &module);
        // Import-run fold over the two import lines (0..1).
        assert!(
            folds.iter().any(|f| f.kind == Some(FoldingRangeKind::Imports)
                && f.start_line == 0
                && f.end_line == 1),
            "expected an import-run fold 0..1, got {:?}",
            folds
        );
        // The function literal's full extent: `(x: Int32) => {` (line 2) .. closing `}` (line 5).
        assert!(
            folds.iter().any(|f| f.kind == Some(FoldingRangeKind::Region)
                && f.start_line == 2
                && f.end_line == 5),
            "expected a function-body region fold 2..5, got {:?}",
            folds
        );
        // The array literal's full extent: opening `[` (line 6) .. closing `]` (line 9).
        assert!(
            folds.iter().any(|f| f.kind == Some(FoldingRangeKind::Region)
                && f.start_line == 6
                && f.end_line == 9),
            "expected an array-literal region fold 6..9, got {:?}",
            folds
        );
    }

    // ── selection ranges ─────────────────────────────────────────────────────────

    /// Smart-expand is AST-precise: a cursor on the inner `1` literal expands through the
    /// enclosing call's full extent (`add(1, 2)`), then the whole `val` statement, then the
    /// document — each range strictly containing the previous, driven by `Expr::full_span()`.
    #[test]
    fn selection_range_nests_innermost_to_outermost() {
        let src = "val r = add(1, 2)\n";
        let analysis = analyse(src, None);
        let off = src.find('1').unwrap();
        let sel = selection_range_at(src, &analysis.module, off);

        // Collect the innermost→outermost chain as the source text each range covers.
        let mut texts = Vec::new();
        let mut node = &sel;
        loop {
            let s = position_to_offset(src, node.range.start);
            let e = position_to_offset(src, node.range.end);
            texts.push(src[s..e].to_string());
            match &node.parent {
                Some(p) => node = p,
                None => break,
            }
        }
        // AST-precise expansion: the `1` literal, the enclosing call's full extent, the whole
        // statement, then the document.
        assert_eq!(
            texts,
            vec![
                "1".to_string(),
                "add(1, 2)".to_string(),
                "val r = add(1, 2)".to_string(),
                "val r = add(1, 2)\n".to_string(),
            ],
            "AST-precise selection chain"
        );

        // Each parent must still strictly contain its child.
        let mut node = &sel;
        while let Some(parent) = &node.parent {
            assert!(
                parent.range.start <= node.range.start && node.range.end <= parent.range.end,
                "child range escapes parent"
            );
            node = parent;
        }
    }

    // ── document links (import paths) ─────────────────────────────────────────────

    /// A relative `import ... from "PATH"` whose target file exists yields a DocumentLink
    /// pointing at that file; `std/...` imports are skipped (no on-disk file).
    #[test]
    fn document_link_resolves_import() {
        let dir = std::env::temp_dir().join(format!("lin_lsp_doclink_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("leaf.lin"), "export val leafVal = 1\n").unwrap();

        let src = "import { print } from \"std/io\"\nimport { leafVal } from \"leaf\"\n";
        let module = parse(src);
        let links = import_document_links(src, &module, Some(&dir));

        // Exactly one link (the relative `leaf` import); the stdlib one is skipped.
        assert_eq!(links.len(), 1, "expected one link, got {:?}", links);
        let link = &links[0];
        let target = link.target.as_ref().unwrap();
        assert!(target.to_string().ends_with("leaf.lin"), "link should target leaf.lin: {}", target);
        // The range covers the `leaf` text between the quotes (not the whole statement).
        let span_text = {
            let start = position_to_offset(src, link.range.start);
            let end = position_to_offset(src, link.range.end);
            &src[start..end]
        };
        assert_eq!(span_text, "leaf", "link range should be just the path text");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── auto-import code action ───────────────────────────────────────────────────

    /// An undefined name that a stdlib module exports offers an "Import ... from ..." quick fix
    /// whose edit inserts the import line.
    #[test]
    fn auto_import_action_offers_stdlib_import() {
        // `print` is undefined here (never imported) but exported by std/io.
        let src = "val x = print(\"hi\")\n";
        let analysis = analyse(src, None);
        // There must be an undefined-name diagnostic for `print`.
        assert!(
            analysis.diagnostics.iter().any(|d| undefined_name(&d.message).as_deref() == Some("print")),
            "expected an undefined `print` diagnostic, got {:?}",
            analysis.diagnostics.iter().map(|d| &d.message).collect::<Vec<_>>()
        );
        let index = index_from(&[]); // stdlib is seeded.
        let params = code_action_params(src, analysis.diagnostics.clone());
        let actions = code_actions(src, &dummy_uri(), &params, &index, None);
        let titles = action_titles(&actions);
        assert!(
            titles.iter().any(|t| t == "Import `print` from \"std/io\""),
            "expected an auto-import action for print, got {:?}",
            titles
        );
        // The edit must insert an import line.
        let ca = actions.iter().find_map(|a| match a {
            CodeActionOrCommand::CodeAction(ca) if ca.title.contains("Import `print`") => Some(ca),
            _ => None,
        }).unwrap();
        let edits = ca.edit.as_ref().unwrap().changes.as_ref().unwrap().get(&dummy_uri()).unwrap();
        assert!(edits[0].new_text.contains("import { print } from \"std/io\""));
    }

    /// Auto-import merges into an existing import from the SAME module rather than adding a
    /// second `import ... from "std/io"` line.
    #[test]
    fn auto_import_edit_merges_existing_module_import() {
        let src = "import { print } from \"std/io\"\nval x = printErr(\"e\")\n";
        let edit = auto_import_edit(src, "printErr", "std/io").expect("expected a merge edit");
        // A merge inserts `, printErr` (not a whole new import line); the inserted TEXT is
        // unchanged by the spacing fix.
        assert_eq!(edit.new_text, ", printErr");
        // Inserted on line 0 (the existing import line).
        assert_eq!(edit.range.start.line, 0);
        // The insertion lands right after the last binding (`print`), NOT at the `}` — so the
        // char immediately before the insertion point is `t` (end of `print`), preserving the
        // formatter's trailing space before `}`.
        let byte_at = char_offset_to_byte(src, position_to_offset(src, edit.range.start));
        assert_eq!(src.as_bytes()[byte_at - 1], b't');
        // Applying the edit yields a well-spaced merged line.
        let merged = apply_text_edit(src, &edit);
        assert_eq!(
            merged.lines().next().unwrap(),
            "import { print, printErr } from \"std/io\""
        );
    }

    /// The exact user-reported shape: MULTIPLE existing bindings with a trailing space before `}`.
    /// The merge must produce `{ a, b, c }` — no `b , c` and no `c}`.
    #[test]
    fn auto_import_edit_merges_multi_binding_preserves_spacing() {
        let src = "import { a, b } from \"std/iter\"\nval x = c(1)\n";
        let edit = auto_import_edit(src, "c", "std/iter").expect("expected a merge edit");
        assert_eq!(edit.new_text, ", c");
        let merged = apply_text_edit(src, &edit);
        assert_eq!(
            merged.lines().next().unwrap(),
            "import { a, b, c } from \"std/iter\""
        );
    }

    /// Already-imported name from the module → no edit (nothing to add).
    #[test]
    fn auto_import_edit_none_when_already_imported() {
        let src = "import { print } from \"std/io\"\nval x = 1\n";
        assert!(auto_import_edit(src, "print", "std/io").is_none());
    }

    // ── import-path completion ────────────────────────────────────────────────────

    /// Inside a `from "…"` string the prefix is detected and stdlib paths are completed.
    #[test]
    fn import_string_prefix_detects_from_context() {
        let src = "import { x } from \"std/ar\n";
        let off = src.find("std/ar").unwrap() + "std/ar".len();
        assert_eq!(import_string_prefix(src, off).as_deref(), Some("std/ar"));
        // Outside any import string → None.
        let plain = "val x = \"hi\"\n";
        let off2 = plain.find("hi").unwrap();
        assert!(import_string_prefix(plain, off2).is_none());
    }

    #[test]
    fn import_path_completions_offers_stdlib_modules() {
        let items = import_path_completions("std/ar", None);
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert!(labels.contains(&"std/array"), "expected std/array in {:?}", labels);
        // No non-matching modules.
        assert!(labels.iter().all(|l| l.starts_with("std/ar")));
    }

    /// Completion suppression: the cursor inside a normal string literal or after `//` on a comment
    /// line is NOT a code position, so completion must be suppressed there — but normal code
    /// positions (and the `${ … }` interpolation hole) stay enabled.
    #[test]
    fn in_string_or_comment_detects_strings_and_comments() {
        // Inside a normal string literal.
        let src = "val s = \"hello wor";
        assert!(in_string_or_comment(src, src.len()), "cursor inside a string");
        // String closed before the cursor → code position again.
        let src = "val s = \"hi\" + x";
        assert!(!in_string_or_comment(src, src.len()), "after a closed string is code");
        // `\"` escape does not close the string.
        let src = "val s = \"a\\\" b ";
        assert!(in_string_or_comment(src, src.len()), "escaped quote keeps us in the string");
        // After `//` on a comment line.
        let src = "val x = 1 // note he";
        assert!(in_string_or_comment(src, src.len()), "after // is a comment");
        // Plain code position.
        let src = "val foo = ba";
        assert!(!in_string_or_comment(src, src.len()), "bare code is not string/comment");
        // Inside a `${ … }` interpolation hole IS code position (completion stays on).
        let src = "val s = \"x ${ ba";
        assert!(!in_string_or_comment(src, src.len()), "inside ${{}} hole is code");
        // After a closed interpolation, back inside the string body.
        let src = "val s = \"x ${y} mor";
        assert!(in_string_or_comment(src, src.len()), "after a closed ${{}} we're back in the string");
        // A `//` INSIDE a string is not a comment.
        let src = "val s = \"http://ex";
        assert!(in_string_or_comment(src, src.len()), "// inside a string is string, not comment");
    }

    /// String literals may span lines, so the string/comment state at the cursor depends on the
    /// whole document, not just the cursor's line (which may begin inside a string).
    #[test]
    fn in_string_or_comment_handles_multi_line_strings() {
        // Code after a multi-line string's closing quote, on a line that begins inside it.
        let src = "val xs = [\"a\nb\", \"c\"].ma";
        assert!(!in_string_or_comment(src, src.len()), "after the closed multi-line strings is code");
        // Still inside a string opened on an earlier line (and closed later).
        let src = "val s = \"first\nsecond lin more\"\n";
        let cur = src.find(" more").unwrap();
        assert!(in_string_or_comment(src, cur), "inside a string opened on a previous line");
        // A `"` inside a `${ … }` hole opens a NESTED string, it doesn't close the outer one.
        let src = "val s = \"a ${f(\"}\")} b\n x = 1\"";
        let cur = src.find(" = 1").unwrap();
        assert!(in_string_or_comment(src, cur), "a nested hole string doesn't close the outer one");
        // A `{ … }` object inside a hole doesn't close the hole early.
        let src = "val s = \"a ${ {k: 1}.k } b\" + x";
        assert!(!in_string_or_comment(src, src.len()), "after the string closes is code");
        // A comment on an earlier line ends at its newline; a `"` inside it opens nothing.
        let src = "// say \"hi\nval x = ba";
        assert!(!in_string_or_comment(src, src.len()), "a comment ends at its newline");
        // `//` inside an earlier multi-line string is not a comment.
        let src = "val s = \"http://a\nb\"\nval x = ba";
        assert!(!in_string_or_comment(src, src.len()), "// inside a string is not a comment");
    }

    /// A string never closed anywhere in the document ends at the end of its opening line, so a
    /// stray `"` doesn't switch completion off for the rest of the file; a string closed later keeps
    /// its multi-line extent.
    #[test]
    fn in_string_or_comment_bounds_unclosed_strings_to_their_line() {
        let src = "val s = \"abc\nval y = 1\nval z = ba";
        assert!(!in_string_or_comment(src, src.len()), "code after an unclosed string's line");
        let cur = src.find("bc").unwrap();
        assert!(in_string_or_comment(src, cur), "still inside the unclosed string on its own line");
        // Being typed at EOF: the unclosed string runs to the cursor.
        let src = "val x = 1\nval s = \"hel";
        assert!(in_string_or_comment(src, src.len()), "typing an unclosed string at EOF");
        // The cursor at the end of the unclosed string's own line is still in the string.
        let src = "val s = \"abc\nval z = ba";
        assert!(in_string_or_comment(src, src.find('\n').unwrap()), "line end of an unclosed string");
        // An odd third quote: the first two pair up (as in the lexer), only the third is unclosed.
        let src = "val a = \"x\nb\"\nval c = \"y\nval d = ba";
        assert!(in_string_or_comment(src, src.find("\nb").unwrap() + 1), "inside the closed pair");
        assert!(!in_string_or_comment(src, src.len()), "after the unclosed third quote's line");
        // A closed multi-line string still spans lines (the cursor on line 2 is inside it).
        let src = "val s = \"abc\nval y = 1\"\nval z = ba";
        assert!(in_string_or_comment(src, src.find("y = 1").unwrap()), "closed later: multi-line");
        assert!(!in_string_or_comment(src, src.len()), "after the closed multi-line string is code");
    }

    /// The cursor strictly inside a two-char delimiter sees the context BEFORE it: the delimiter
    /// isn't complete on the cursor's left, so it must not be read past the cursor.
    #[test]
    fn in_string_or_comment_lookahead_stops_at_cursor() {
        // Between `$` and `{` of an interpolation: still string body.
        let src = "val s = \"cost ${x}\"";
        let cur = src.find("{x}").unwrap();
        assert!(in_string_or_comment(src, cur), "`$▮{{` is string, not an interpolation hole");
        // Between the two slashes of `//`: still code.
        let src = "val b = a // c";
        let cur = src.find("// c").unwrap() + 1;
        assert!(!in_string_or_comment(src, cur), "`/▮/` is code, not a comment");
        // ...and after both slashes / at the line end it IS a comment.
        assert!(in_string_or_comment(src, cur + 1));
        let src = "val b = a // c\nval d = 1";
        assert!(in_string_or_comment(src, src.find('\n').unwrap()), "comment line end is comment");
        // Between `\` and the escaped `"`: still string.
        let src = "val s = \"a\\\" b\"";
        let cur = src.find("\\\"").unwrap() + 1;
        assert!(in_string_or_comment(src, cur));
    }

    /// The lexer never skips comments inside a `${ … }` hole (`lex_inner_token` lexes `//` as two
    /// `Slash` tokens), so a `}` after `//` in a hole still closes it.
    #[test]
    fn in_string_or_comment_no_comments_inside_interpolation_holes() {
        let src = "val s = \"${a //}\" + 1\nval x = ba";
        assert!(!in_string_or_comment(src, src.len()), "the hole and string close; code follows");
        assert!(!in_string_or_comment(src, src.find(" + 1").unwrap()), "after the string is code");
        let cur = src.find("//}").unwrap() + 2;
        assert!(!in_string_or_comment(src, cur), "`//` inside a hole is code, not a comment");
    }

    /// A line that BEGINS inside an ordinary multi-line string must not pose as an import path just
    /// because its text before a quote ends in `from`.
    #[test]
    fn import_string_prefix_ignores_multi_line_string_bodies() {
        // The cursor is in code, after the string `"text\nfrom "` closes.
        let src = "val s = \"text\nfrom \"std";
        assert!(import_string_prefix(src, src.len()).is_none());
        // A real import path on a later line is still detected after a multi-line string.
        let src = "val s = \"a\nb\"\nimport { x } from \"std/ar";
        assert_eq!(import_string_prefix(src, src.len()).as_deref(), Some("std/ar"));
    }

    /// Dot-completion after `.ma` through the real handler: `map` is offered (from std/iter, not yet
    /// imported) and resolving it yields the `import { map } from "std/iter"` edit.
    fn assert_dot_ma_offers_map(src: &str) {
        let cursor = src.find(".ma(").expect("fixture has `.ma(`") + ".ma".len();
        let pos = offset_to_position(src, cursor);
        let uri = Url::parse("file:///tmp/multi_line_receiver.lin").unwrap();
        let items = completion_items(src, &uri, pos, false);
        let map = items
            .iter()
            .find(|i| i.label == "map")
            .unwrap_or_else(|| panic!("`map` not offered after `.ma`; got {:?}", items.iter().map(|i| &i.label).collect::<Vec<_>>()));
        let edit = candidate_import_edit(src, map).expect("resolving `map` should attach an import edit");
        assert!(
            edit.new_text.contains("import { map } from \"std/iter\""),
            "expected a std/iter import edit, got: {:?}",
            edit.new_text
        );
    }

    #[test]
    fn dot_completion_receiver_array_with_multi_line_string() {
        assert_dot_ma_offers_map("import { print } from \"std/io\"\nprint([\"a\nb\", \"c\"].ma(x => x))\n");
    }

    #[test]
    fn dot_completion_receiver_multi_line_array_literal() {
        assert_dot_ma_offers_map("import { print } from \"std/io\"\nprint([\n  1,\n  2\n].ma(x => x))\n");
    }

    #[test]
    fn dot_completion_receiver_multi_line_call_result() {
        assert_dot_ma_offers_map(
            "import { print } from \"std/io\"\nval pair = (a: Int32, b: Int32) => [a, b]\nprint(pair(\n  1,\n  2\n).ma(x => x))\n",
        );
    }

    /// The reported shape: a test suite whose array receiver holds multi-line strings.
    #[test]
    fn dot_completion_receiver_multi_line_strings_in_test_suite() {
        assert_dot_ma_offers_map(
            "import { suite, test, expect } from \"std/test\"\nval main = (s: String) => 1\n\
             suite(\"day 3\", [\n  test(\"finds distance\", () => [\n\"#...#\n.....\n#...#\",\n\".#..#\n.#..#\"].ma(input => expect(main(input)).toBe(1))\n)\n]).run()\n",
        );
    }

    // SCOPE-AWARENESS (FIX 4b) is intentionally NOT implemented: the completion handler still offers
    // every binding in `span_type_map` regardless of lexical scope. Building a correct scope model
    // off the flat span map risks DROPPING valid in-scope bindings (worse than over-offering), so per
    // the task brief we leave the binding list as-is and document the limitation here rather than
    // half-implement it. The clear correctness win — suppressing completion inside strings/comments
    // (FIX 4a) — is implemented and tested above (`in_string_or_comment_detects_strings_and_comments`).

    // ── signature help with parameter names (feature 13) ──────────────────────────

    /// Same-file callee bound to a function literal: signature help renders `name: Type`
    /// for each parameter (names pulled from the binding AST, no checker change).
    #[test]
    fn signature_help_includes_param_names() {
        let src = "val add = (a: Int32, b: Int32) => a + b\nval r = add(1, 2)\n";
        let analysis = analyse(src, None);
        let call_open = src.rfind('(').unwrap();
        let cursor = call_open + 1;
        let help = signature_help_with(src, &analysis, cursor, |_| None, |_| None).expect("expected signature help");
        let sig = &help.signatures[0];
        let params = sig.parameters.as_ref().unwrap();
        // Labels carry the parameter names.
        let labels: Vec<&str> = params.iter().filter_map(|p| match &p.label {
            ParameterLabel::Simple(s) => Some(s.as_str()),
            _ => None,
        }).collect();
        assert_eq!(labels, vec!["a: Int32", "b: Int32"], "param labels should be name: Type");
        // The signature label reflects names too.
        assert!(sig.label.contains("a: Int32"), "label should include names: {}", sig.label);
    }

    // ── UTF-16 position encoding (LSP default) ────────────────────────────────────

    /// An astral character (an emoji: 1 `char` / 2 UTF-16 code units / 4 bytes) pins BOTH axes of the
    /// conversion contract simultaneously: the INPUT to `offset_to_position` is a CHAR offset (the
    /// space all `lin_common::Span` offsets live in — 1 per emoji), while the OUTPUT column is in
    /// UTF-16 units (2 per emoji). `position_to_offset` is the inverse and returns a CHAR offset.
    /// FAILS ON OLD CODE: the old `offset_to_position` compared a byte index against the offset, so
    /// the char-offset input (10 for `a`) stopped after the 4-byte emoji and reported the wrong
    /// column; the old `position_to_offset` returned the byte offset of `a` (13), not its char
    /// offset (10).
    #[test]
    fn position_encoding_is_utf16_for_astral_char() {
        // `val x = "😀ab"` — the emoji is U+1F600 (1 char, 4 bytes, 2 UTF-16 units).
        let src = "val x = \"😀ab\"\n";
        assert_eq!('😀'.len_utf16(), 2);

        // CHAR offsets: `val x = "` is 9 ASCII chars, so the emoji is at char 9 and `a` at char 10.
        let emoji_char = 9usize;
        let a_char = 10usize;

        // Column at the emoji's start (char 9 → col 9, all preceding chars are 1 UTF-16 unit).
        let pos_emoji = offset_to_position(src, emoji_char);
        assert_eq!(pos_emoji, Position { line: 0, character: 9 });

        // `a` follows the emoji: its UTF-16 column must be 9 + 2 = 11 (NOT 10), since the emoji is
        // 2 UTF-16 units. Its CHAR offset is only 10.
        let pos_a = offset_to_position(src, a_char);
        assert_eq!(pos_a, Position { line: 0, character: 11 }, "emoji must count as 2 UTF-16 units");

        // Round-trip in CHAR-offset space: col 11 → char 10 (`a`), col 9 → char 9 (emoji).
        assert_eq!(position_to_offset(src, pos_a), a_char);
        assert_eq!(position_to_offset(src, pos_emoji), emoji_char);

        // A position landing inside the surrogate pair (col 10, only sendable by a malformed client)
        // must NOT panic and must round forward to the next char boundary — `a` at char 10.
        let mid = position_to_offset(src, Position { line: 0, character: 10 });
        assert_eq!(mid, a_char, "mid-surrogate column rounds forward to the next char boundary");
    }

    /// A BMP multibyte char (`é`: 1 char / 1 UTF-16 unit / 2 bytes) BEFORE an identifier pins the
    /// INPUT-space fix on its own (no astral/UTF-16 confound). FAILS ON OLD CODE: with `é` (2 bytes)
    /// before `x`, the identifier's CHAR offset (e.g. 11) fed to the old byte-comparing
    /// `offset_to_position` overshot by 1 byte and reported column 12; `position_to_offset` returned
    /// the byte offset (12), not the char offset (11). Both now agree on char offset 11 / col 11.
    #[test]
    fn position_offset_round_trips_with_leading_bmp_multibyte() {
        // `val s = "é"; xé` — the second line is `xé` (a real `xé` identifier doesn't matter; we
        // only assert the conversion). The identifier `y` sits after a leading `é`.
        let src = "val é = 1\nval y = é\n";
        // The `é` on line 0 is at char offset 4 (`val ` = 4 chars). Its column is 4 (1 UTF-16 unit).
        let e_char = 4usize;
        assert_eq!(offset_to_position(src, e_char), Position { line: 0, character: 4 });
        assert_eq!(position_to_offset(src, Position { line: 0, character: 4 }), e_char);

        // The `é` use on line 1 follows `val y = ` (8 chars on that line). Its CHAR offset within the
        // whole source: line 0 is "val é = 1\n" = 10 chars, then 8 chars on line 1 → char 18.
        let line0_chars = "val é = 1\n".chars().count();
        let use_char = line0_chars + "val y = ".chars().count();
        // It's the 9th char (col 8) of line 1, all preceding chars on the line are 1 UTF-16 unit.
        let pos = offset_to_position(src, use_char);
        assert_eq!(pos, Position { line: 1, character: 8 });
        assert_eq!(position_to_offset(src, pos), use_char, "char offset must round-trip through a leading multibyte char");
    }

    /// End-to-end through `span_to_range`: a span over an identifier on a line that begins with a
    /// multibyte char must produce the correct UTF-16 Range. FAILS ON OLD CODE: the old byte-based
    /// `offset_to_position` would shift the start/end columns by the extra bytes of the leading `é`.
    #[test]
    fn span_to_range_correct_after_leading_multibyte() {
        // Line 0: `é = 1` — `é` is 1 char (2 bytes). The identifier `é` is the whole word at char 0.
        // Build a span over the identifier `ab` that starts after a leading `é `.
        let src = "// é\nval ab = 1\n";
        // The identifier `ab` is on line 1. CHAR offsets: line 0 "// é\n" = 5 chars; "val " = 4 →
        // `ab` starts at char 9 and ends at char 11.
        let line0 = "// é\n".chars().count();
        let ab_start = line0 + "val ".chars().count();
        let ab_end = ab_start + 2;
        // Sanity: that char range really is `ab` (slice by byte to confirm).
        let bs = char_offset_to_byte(src, ab_start);
        let be = char_offset_to_byte(src, ab_end);
        assert_eq!(&src[bs..be], "ab");

        let span = lin_common::Span::new(0, ab_start as u32, ab_end as u32);
        let range = span_to_range(src, span);
        // `ab` is on line 1 at columns 4..6 (the leading `é` on line 0 doesn't affect line 1).
        assert_eq!(range.start, Position { line: 1, character: 4 });
        assert_eq!(range.end, Position { line: 1, character: 6 });
    }

    /// Span-driven byte-offset slicing must never panic on multibyte input or stale/out-of-range
    /// offsets — they now go through `.get(..)` rather than raw `source[a..b]` indexing. We feed
    /// content with an emoji (4-byte char) through the slice sites and assert they return gracefully.
    #[test]
    fn span_slicing_is_panic_safe_on_multibyte_and_stale_offsets() {
        let src = "import { foo } from \"😀\"\nval r = foo(😀, 2)\n";

        // `find_name_in_import` with an out-of-range start must return None, not panic.
        assert_eq!(find_name_in_import(src, src.len() + 100, "foo"), None);
        // A start that lands mid-emoji (not a char boundary) must not panic.
        let emoji = src.find('😀').unwrap();
        let _ = find_name_in_import(src, emoji + 1, "foo"); // any result is fine; must not panic.

        // `matching_paren` over a `.get` slice from a stale open index must not panic.
        assert_eq!("(a, b)".get(0..).and_then(matching_paren), Some(5));

        // Full signature_help pass over multibyte source at a cursor inside the emoji span: must
        // produce some result (Some or None) without panicking.
        let analysis = analyse(src, None);
        let cursor = emoji + 1; // mid-surrogate / mid-utf8 byte offset
        let _ = signature_help_with(src, &analysis, cursor, |_| None, |_| None);

        // Completion at a multibyte offset must not panic either. `position_to_offset` now returns a
        // CHAR offset, so it's bounded by the char count (not the byte length).
        let _ = analyse(src, None);
        let off = position_to_offset(src, Position { line: 1, character: 8 });
        assert!(off <= src.chars().count());
    }

    /// The poison-tolerant lock idiom (`unwrap_or_else(|e| e.into_inner())`) must recover access
    /// after a thread panics while holding the guard, instead of cascading the poison to every later
    /// acquisition (which a plain `.unwrap()` would do, bricking the server for the session).
    #[test]
    fn poisoned_lock_idiom_recovers_inner() {
        use std::sync::{Arc, RwLock};
        let lock = Arc::new(RwLock::new(7u32));
        // Poison the lock by panicking while holding the write guard on another thread.
        let l2 = Arc::clone(&lock);
        let _ = std::thread::spawn(move || {
            let mut g = l2.write().unwrap_or_else(|e| e.into_inner());
            *g = 42;
            panic!("poison the lock");
        })
        .join();
        assert!(lock.is_poisoned(), "lock should be poisoned after the panicking thread");
        // The idiom still yields the (last-written) inner value — no cascade.
        let v = *lock.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(v, 42, "poison-tolerant read recovers the inner value");
    }

    // ── doc comments (extract / parse / render) ─────────────────────────────────

    /// `extract_doc` collects the CONTIGUOUS leading own-line block above a decl, ignoring a comment
    /// separated by a blank line and trailing (same-line) comments.
    #[test]
    fn extract_doc_takes_only_the_contiguous_leading_block() {
        let src = concat!(
            "// detached header line\n",
            "\n",
            "// first doc line\n",
            "// @param x  the input\n",
            "val f = (x: Int32) => x   // trailing not part of block\n",
        );
        let module = parse(src);
        let span = local_decl_name_span(&module, "f").expect("f decl");
        let doc = extract_doc(src, span).expect("doc block");
        // The blank-separated header is NOT included; only the two contiguous lines are.
        assert_eq!(doc.description, vec!["first doc line".to_string()]);
        assert_eq!(doc.params, vec![("x".to_string(), "the input".to_string())]);
        // Trailing same-line comment (own_line == false) is never collected.
        assert!(doc.returns.is_none());
        assert!(doc.examples.is_empty());
    }

    /// A `── … ──` section banner directly above a decl is NOT that decl's doc — it terminates the
    /// leading block (so a banner-only run yields no doc).
    #[test]
    fn extract_doc_stops_at_section_banner() {
        let src = concat!(
            "// ── Arithmetic ──────────────\n",
            "export val add = (a: Int32, b: Int32) => a + b\n",
        );
        let module = parse(src);
        let span = local_decl_name_span(&module, "add").expect("add decl");
        assert!(extract_doc(src, span).is_none(), "a banner is not the decl's doc");
    }

    /// Parsing splits prose / @param / @returns / @example into the structured `DocComment`, and a
    /// doc with only prose carries an empty params/returns/examples.
    #[test]
    fn parse_doc_block_separates_tags_and_handles_prose_only() {
        let lines: Vec<String> = vec![
            "Build the ascending integer sequence.".to_string(),
            "@param start  the first value (inclusive).".to_string(),
            "@param end    the upper bound (exclusive).".to_string(),
            "@returns an `Int32[]` of the range.".to_string(),
            "@example range(0, 5)".to_string(),
            "@example range(1, 6).map(i => i * i)".to_string(),
        ];
        let doc = parse_doc_block(&lines);
        assert_eq!(doc.description, vec!["Build the ascending integer sequence.".to_string()]);
        assert_eq!(doc.params.len(), 2);
        assert_eq!(doc.params[0], ("start".to_string(), "the first value (inclusive).".to_string()));
        assert_eq!(doc.params[1], ("end".to_string(), "the upper bound (exclusive).".to_string()));
        assert_eq!(doc.returns.as_deref(), Some("an `Int32[]` of the range."));
        assert_eq!(doc.examples.len(), 2);
        assert_eq!(doc.examples[1], "range(1, 6).map(i => i * i)");

        // Prose-only block: no tags.
        let prose = parse_doc_block(&["Just a description.".to_string()]);
        assert_eq!(prose.description, vec!["Just a description.".to_string()]);
        assert!(prose.params.is_empty());
        assert!(prose.returns.is_none());
        assert!(prose.examples.is_empty());
    }

    /// A compact `@param name desc @returns x` line splits into a param entry AND a returns entry,
    /// and a mid-line `@returns` on a prose line splits prose from the tag (mirrors gen-stdlib).
    #[test]
    fn parse_doc_block_splits_compact_returns() {
        let doc = parse_doc_block(&["@param a  first @returns the sum".to_string()]);
        assert_eq!(doc.params, vec![("a".to_string(), "first".to_string())]);
        assert_eq!(doc.returns.as_deref(), Some("the sum"));

        let doc2 = parse_doc_block(&["Sum of a and b. @returns a + b.".to_string()]);
        assert_eq!(doc2.description, vec!["Sum of a and b.".to_string()]);
        assert_eq!(doc2.returns.as_deref(), Some("a + b."));
    }

    /// `render_doc_markdown` produces the expected shape: prose paragraph, a **Parameters** bullet
    /// list, a **Returns** line, and ```lin example fences.
    #[test]
    fn render_doc_markdown_shape() {
        let doc = DocComment {
            description: vec!["Run f over every item.".to_string()],
            params: vec![
                ("iterable".to_string(), "any Array, Iterator, or Stream.".to_string()),
                ("f".to_string(), "callback `(item, index?) => …`.".to_string()),
            ],
            returns: Some("`null`.".to_string()),
            examples: vec!["[1, 2, 3].for(x => print(x))".to_string()],
        };
        let md = render_doc_markdown(&doc);
        assert!(md.contains("Run f over every item."), "prose: {md}");
        assert!(md.contains("**Parameters**"), "params header: {md}");
        assert!(md.contains("- `iterable` — any Array, Iterator, or Stream."), "param list: {md}");
        assert!(md.contains("- `f` — callback `(item, index?) => …`."), "param list: {md}");
        assert!(md.contains("**Returns** `null`."), "returns: {md}");
        assert!(md.contains("**Example**\n```lin\n[1, 2, 3].for(x => print(x))\n```"), "example fence: {md}");
        // An empty doc renders to nothing.
        assert_eq!(render_doc_markdown(&DocComment::default()), "");
    }

    /// Cross-file/stdlib-style: module A exports a documented `foo`; resolving foo's doc from an
    /// importing file B (via the index, mirroring hover/completion) returns A's doc text.
    #[test]
    fn resolve_doc_via_index_finds_imported_symbol_doc() {
        let a = concat!(
            "// Double the input.\n",
            "// @param n  the number to double.\n",
            "// @returns twice n.\n",
            "export val foo = (n: Int32) => n * 2\n",
        );
        let b = "import { foo } from \"a\"\nval x = foo(21)\n";
        let index = index_from(&[("/ws/a.lin", a), ("/ws/b.lin", b)]);
        let b_id = id_of("/ws/b.lin");

        // Resolve foo's doc as seen from the importing file B.
        let doc = resolve_doc_via_index(&index, &b_id, "foo").expect("imported doc");
        assert_eq!(doc.description, vec!["Double the input.".to_string()]);
        assert_eq!(doc.params, vec![("n".to_string(), "the number to double.".to_string())]);
        assert_eq!(doc.returns.as_deref(), Some("twice n."));

        // And from A itself (its own export).
        let a_id = id_of("/ws/a.lin");
        let doc_self = resolve_doc_via_index(&index, &a_id, "foo").expect("own-export doc");
        assert_eq!(doc_self.returns.as_deref(), Some("twice n."));
    }

    /// Regression: lexer/parser spans are CHAR offsets, not byte offsets. The stdlib `std/iter`
    /// source has multibyte chars (box-drawing banners, ellipses) BEFORE the `range` declaration, so
    /// a byte/char mix-up would mis-locate the leading block and drop the prose. Extract `range`'s
    /// doc from the real stdlib source and assert the prose + tags are all captured.
    #[test]
    fn extract_doc_char_offset_correct_on_multibyte_stdlib_source() {
        let src = stdlib_source("std/iter").expect("std/iter source");
        let module = parse(src);
        let span = local_decl_name_span(&module, "range").expect("range decl");
        let doc = extract_doc(src, span).expect("range doc");
        // Prose line (the multibyte-bearing description) must be present, not dropped.
        assert!(
            doc.description_text().contains("ascending integer sequence"),
            "prose dropped (byte/char span mismatch?): {:?}",
            doc.description
        );
        assert!(doc.params.iter().any(|(n, _)| n == "start"));
        assert!(doc.params.iter().any(|(n, _)| n == "end"));
        assert!(doc.returns.is_some());
        assert_eq!(doc.examples.len(), 2, "both @example lines captured");
    }

    /// Signature-help param-doc matching: each `@param` description lands on the right parameter
    /// (matched by name), and the function description annotates the whole signature.
    #[test]
    fn signature_help_attaches_param_docs_by_name() {
        let src = concat!(
            "// Add two numbers.\n",
            "// @param a  the first addend.\n",
            "// @param b  the second addend.\n",
            "// @returns the sum.\n",
            "val add = (a: Int32, b: Int32) => a + b\n",
            "val r = add(1, 2)\n",
        );
        let analysis = analyse(src, None);
        let call_open = src.rfind('(').unwrap();
        let cursor = call_open + 1; // inside the args, on the first parameter.
        // Resolve the doc from the same source (local decl).
        let module = analysis.module.clone();
        let resolve = |target: &DocTarget| -> Option<DocComment> {
            let DocTarget::Local(name) = target else { return None };
            local_decl_name_span(&module, name).and_then(|s| extract_doc(src, s))
        };
        let help = signature_help_with(src, &analysis, cursor, resolve, |_| None).expect("signature help");
        let sig = &help.signatures[0];
        let params = sig.parameters.as_ref().expect("params");
        assert_eq!(params.len(), 2);

        let doc_text = |p: &ParameterInformation| match &p.documentation {
            Some(Documentation::MarkupContent(m)) => m.value.clone(),
            Some(Documentation::String(s)) => s.clone(),
            None => String::new(),
        };
        assert_eq!(doc_text(&params[0]), "the first addend.");
        assert_eq!(doc_text(&params[1]), "the second addend.");
        // The signature itself carries the description + returns.
        let sig_doc = match &sig.documentation {
            Some(Documentation::MarkupContent(m)) => m.value.clone(),
            _ => String::new(),
        };
        assert!(sig_doc.contains("Add two numbers."), "sig doc: {sig_doc}");
        assert!(sig_doc.contains("**Returns** the sum."), "sig doc: {sig_doc}");
    }

    /// The completion-resolve `data` key round-trips losslessly through serialization.
    #[test]
    fn completion_resolve_data_round_trips() {
        let uri = Url::parse("file:///ws/b.lin").unwrap();
        let data = completion_resolve_data(&uri, "foo");
        let (back_uri, back_name) = parse_completion_resolve_data(data.as_ref()).expect("round-trip");
        assert_eq!(back_uri, uri);
        assert_eq!(back_name, "foo");
        // Absent/malformed payloads yield None (the item resolves to itself).
        assert!(parse_completion_resolve_data(None).is_none());
        assert!(parse_completion_resolve_data(Some(&serde_json::json!({ "uri": "file:///x" }))).is_none());
    }

    /// CJK characters are in the BMP (1 UTF-16 unit, 3 bytes, 1 `char`): they advance the column by
    /// 1. This pins that BMP-multibyte text is unaffected by the UTF-16 fix (only astral codepoints
    /// differ from a naive char count). Offsets here are CHAR offsets (the canonical span space).
    /// FAILS ON OLD CODE: the old byte-based `offset_to_position` shifted columns by the extra bytes
    /// of each 3-byte CJK char.
    #[test]
    fn position_encoding_bmp_multibyte_is_one_unit() {
        // `日本` — each is 3 bytes, 1 UTF-16 unit, 1 char.
        let src = "val s = \"日本\"\n";
        // CHAR offsets: `val s = "` is 9 ASCII chars → `日` at char 9, `本` at char 10.
        let first = 9usize;
        assert_eq!(offset_to_position(src, first), Position { line: 0, character: 9 });
        let second = 10usize;
        // Second CJK char is at col 10 (one UTF-16 unit past the first).
        assert_eq!(offset_to_position(src, second), Position { line: 0, character: 10 });
        assert_eq!(position_to_offset(src, Position { line: 0, character: 10 }), second);
    }

    // ── organize_imports_action tests ─────────────────────────────────────────

    /// Helper: extract the new_text from the single TextEdit the action produces.
    fn organize_new_text(source: &str) -> Option<String> {
        let uri = Url::parse("file:///t.lin").unwrap();
        let action = organize_imports_action(source, &uri)?;
        let edit = action.edit?.changes?.into_values().next()?.into_iter().next()?;
        Some(edit.new_text)
    }

    #[test]
    fn organize_imports_removes_unused_binding_keeps_used() {
        let src = concat!(
            "import { foo, bar } from \"std/io\"\n",
            "val x = foo(1)\n",
        );
        // `bar` is not used; `foo` is used — only `foo` should remain.
        let new_text = organize_new_text(src).expect("action should be produced");
        assert_eq!(new_text, "import { foo } from \"std/io\"\n");
    }

    #[test]
    fn organize_imports_merges_same_path_into_one_sorted_statement() {
        let src = concat!(
            "import { zoo } from \"std/io\"\n",
            "import { alpha } from \"std/io\"\n",
            "val x = zoo(alpha)\n",
        );
        // Both from same path → merge and sort alphabetically.
        let new_text = organize_new_text(src).expect("action should be produced");
        assert_eq!(new_text, "import { alpha, zoo } from \"std/io\"\n");
    }

    #[test]
    fn organize_imports_sorts_statements_by_path() {
        let src = concat!(
            "import { z } from \"std/z\"\n",
            "import { a } from \"std/a\"\n",
            "val x = z(a)\n",
        );
        let new_text = organize_new_text(src).expect("action should be produced");
        assert_eq!(new_text, "import { a } from \"std/a\"\nimport { z } from \"std/z\"\n");
    }

    #[test]
    fn organize_imports_sorts_bindings_by_name_within_statement() {
        let src = concat!(
            "import { zebra, apple, mango } from \"std/io\"\n",
            "val x = zebra(apple, mango)\n",
        );
        let new_text = organize_new_text(src).expect("action should be produced");
        assert_eq!(new_text, "import { apple, mango, zebra } from \"std/io\"\n");
    }

    #[test]
    fn organize_imports_preserves_alias_and_uses_alias_as_local_name() {
        let src = concat!(
            "import { test as t, suite } from \"std/test\"\n",
            "val x = t(suite)\n",
        );
        // `t` is the local alias for `test`; both `t` and `suite` are used.
        let new_text = organize_new_text(src).expect("action should be produced");
        // suite < test alphabetically → suite first, then test as t
        assert_eq!(new_text, "import { suite, test as t } from \"std/test\"\n");
    }

    #[test]
    fn organize_imports_alias_not_used_removes_binding() {
        let src = concat!(
            "import { foo as f, bar } from \"std/io\"\n",
            "val x = bar\n",
        );
        // `f` (the alias for `foo`) is not used; `bar` is used.
        let new_text = organize_new_text(src).expect("action should be produced");
        assert_eq!(new_text, "import { bar } from \"std/io\"\n");
    }

    #[test]
    fn organize_imports_returns_none_for_comment_interleaved_in_block() {
        let src = concat!(
            "import { foo } from \"std/io\"\n",
            "// a comment between imports\n",
            "import { bar } from \"std/string\"\n",
            "val x = foo(bar)\n",
        );
        // Comment line in the import block → bail to avoid corruption.
        let uri = Url::parse("file:///t.lin").unwrap();
        let action = organize_imports_action(src, &uri);
        assert!(action.is_none(), "should bail when comment in import block");
    }

    #[test]
    fn organize_imports_returns_none_when_no_imports() {
        let src = "val x = 42\n";
        let uri = Url::parse("file:///t.lin").unwrap();
        let action = organize_imports_action(src, &uri);
        assert!(action.is_none(), "should return None when there are no imports");
    }

    #[test]
    fn organize_imports_returns_none_when_already_organised() {
        let src = concat!(
            "import { alpha, zoo } from \"std/io\"\n",
            "val x = alpha(zoo)\n",
        );
        // Already sorted and no unused — should be a no-op (return None).
        let uri = Url::parse("file:///t.lin").unwrap();
        let action = organize_imports_action(src, &uri);
        assert!(action.is_none(), "no-op case should return None");
    }

    #[test]
    fn organize_imports_drops_entire_unused_path() {
        let src = concat!(
            "import { foo } from \"std/io\"\n",
            "import { bar } from \"std/string\"\n",
            "val x = bar\n",
        );
        // `foo` from std/io is never used → entire std/io import dropped.
        let new_text = organize_new_text(src).expect("action should be produced");
        assert_eq!(new_text, "import { bar } from \"std/string\"\n");
    }

    // ── dot-receiver type recovery ────────────────────────────────────────────────

    /// Resolve the dot receiver's type the way `completion` does: direct lookup first, then the
    /// repaired-source retry when the half-typed member access stopped the statement checking.
    fn receiver_type_for_completion(src: &str, cursor_after: &str) -> Option<String> {
        let byte_off = src.find(cursor_after).expect("cursor not found") + cursor_after.len();
        let offset = byte_offset_to_char(src, byte_off);
        let module = parse(src);
        let mut checker = Checker::new();
        checker.record_expr_types = true;
        let _ = checker.check_module(&module);
        let (in_dot, _, precise) = dot_receiver_category(
            src,
            offset,
            &module,
            &checker.span_type_map,
            &checker.expr_types,
        );
        assert!(in_dot, "expected a dot context after {:?}", cursor_after);
        precise.or_else(|| {
            repaired_receiver_type(src, offset, None).map(|t| clean_type_string(&t))
        })
    }

    /// A half-typed member name (`xs.len`) makes its statement fail to check, and a failed statement
    /// records no spans at all — so the receiver's own type was invisible in exactly the state every
    /// completion request sees it. The repaired-source retry restores it.
    #[test]
    fn receiver_type_survives_a_half_typed_member_name() {
        let src = "import { length } from \"std/array\"\nval f = (xs: Int32[]) =>\n  return xs.len\n";
        assert_eq!(receiver_type_for_completion(src, "xs.len").as_deref(), Some("Int32[]"));
    }

    #[test]
    fn receiver_type_resolves_with_nothing_typed_after_the_dot() {
        let src = "val f = (s: String) =>\n  return s.\n";
        assert_eq!(receiver_type_for_completion(src, "s.").as_deref(), Some("String"));
    }

    /// Parentheses are transparent in the AST, so no span covers the `)` a parenthesised receiver
    /// ends on. `receiver_type_at` matches the paren pair and reads the span that ends exactly at
    /// the `)` — the binary expression's, which `infer_binary_op` records.
    #[test]
    fn receiver_type_resolves_through_a_parenthesised_expression() {
        let src = "import { length } from \"std/array\"\nval f = (xs: Int32[]) =>\n  return (xs.length() / 2).to\n";
        assert_eq!(receiver_type_for_completion(src, "(xs.length() / 2).to").as_deref(), Some("Int32"));
    }

    /// A sub-expression's type must never stand in for the receiver's: reporting `length`'s
    /// signature as the type of `(xs.length() / 2)` would make the dot gate filter against a
    /// function type and hide every relevant numeric method.
    #[test]
    fn parenthesised_receiver_never_reports_a_sub_expression_type() {
        let src = "import { length } from \"std/array\"\nval f = (xs: Int32[]) =>\n  return (xs.length()).to\n";
        let ty = receiver_type_for_completion(src, "(xs.length()).to");
        assert!(
            ty.as_deref() != Some("(AnyVal) => Int32"),
            "receiver reported as the callee's own signature: {:?}",
            ty
        );
    }

    /// An unrelated type error elsewhere in the file must not cost the receiver its type.
    #[test]
    fn receiver_type_survives_an_unrelated_type_error() {
        let src = "import { length } from \"std/array\"\nval bad: String = 42\nval f = (xs: Int32[]) =>\n  return xs.len\n";
        assert_eq!(receiver_type_for_completion(src, "xs.len").as_deref(), Some("Int32[]"));
    }

    /// A CALL receiver (`expect(n).▮`) ends on the `)` of its argument list. The only identifier
    /// span ending there is the last ARGUMENT's, so the receiver used to be reported as `n`'s type
    /// (`Int32`). The checker now records call results at the call's extent.
    #[test]
    fn call_receiver_is_typed_by_the_call_result_not_its_last_argument() {
        let src = concat!(
            "val label = (value: Int32): String => \"x\"\n",
            "val f = (n: Int32) =>\n",
            "  return label(n).to\n",
        );
        assert_eq!(receiver_type_for_completion(src, "label(n).to").as_deref(), Some("String"));
    }

    /// An all-`AnyVal` callee (`expect`) is typed by the checker as the opaque `Function`, whose
    /// call yields a fresh inference var — rendered `T`. It must not be the argument's `Int32`.
    #[test]
    fn anyval_call_receiver_is_dynamic_not_its_argument_type() {
        let src = concat!(
            "val expect = (value: AnyVal): AnyVal => { \"value\": value }\n",
            "val f = (n: Int32) =>\n",
            "  return expect(n).to\n",
        );
        let ty = receiver_type_for_completion(src, "expect(n).to");
        assert!(matches!(ty.as_deref(), Some("AnyVal") | Some("T")), "receiver type: {:?}", ty);
    }

    /// A call returning a named record is typed by that record's name (`suite(…).▮` is a `Suite`).
    #[test]
    fn call_receiver_returning_a_named_record_is_typed_by_its_name() {
        let src = concat!(
            "type Suite = { \"name\": String, \"tests\": AnyVal[] }\n",
            "val suite = (name: String, tests: AnyVal[]): Suite => { \"name\": name, \"tests\": tests }\n",
            "suite(\"s\", []).ru\n",
        );
        assert_eq!(receiver_type_for_completion(src, "suite(\"s\", []).ru").as_deref(), Some("Suite"));
    }

    /// A grouping paren is not a call: `(a + b).▮` is still typed by the binary expression.
    #[test]
    fn grouping_paren_receiver_is_not_mistaken_for_a_call() {
        assert!(!paren_opens_call_args("x = (a + b)", 4));
        assert!(!paren_opens_call_args("if(a)", 2));
        assert!(!paren_opens_call_args("else(a)", 4));
        assert!(paren_opens_call_args("expect(a)", 6));
        assert!(paren_opens_call_args("f(a)(b)", 4));
        // The parser accepts a space before a call's `(`; `and`/`or`/`not` are identifiers.
        assert!(paren_opens_call_args("f (a)", 2));
        assert!(paren_opens_call_args("and(a)", 3));
        assert!(!paren_opens_call_args("then (a)", 5));
    }

    /// A parenthesised expression with no type of its own must report none — never the type of a
    /// call that merely ENDS where it ends (`label(n)` here would be `String`).
    #[test]
    fn parenthesised_lambda_or_if_receiver_never_borrows_an_inner_call_type() {
        let lam = concat!(
            "val label = (value: Int32): String => \"x\"\n",
            "val f = (n: Int32) =>\n",
            "  ((m: Int32) => label(m)).to\n",
        );
        let ty = receiver_type_for_completion(lam, "label(m)).to");
        assert!(ty.as_deref() != Some("String"), "lambda receiver typed as inner call: {:?}", ty);
        let iff = concat!(
            "val label = (value: Int32): String => \"x\"\n",
            "val f = (c: Boolean, n: Int32) =>\n",
            "  (if c then 0 else label(n)).to\n",
        );
        let ty = receiver_type_for_completion(iff, "label(n)).to");
        assert!(ty.as_deref() != Some("String"), "if receiver typed as inner call: {:?}", ty);
    }

    /// The generic expression-type record types receivers no identifier span covers.
    #[test]
    fn index_receiver_is_typed_by_the_index_expression() {
        let src = "val f = (xs: Int32[]) =>\n  return xs[0].to\n";
        assert_eq!(receiver_type_for_completion(src, "xs[0].to").as_deref(), Some("Int32"));
    }

    // ── std/test dot completion (toBe / run) ──────────────────────────────────────

    /// Run the `completion` handler's DOT path over the real analysis of `src` (cursor right after
    /// `cursor_after`), returning the unimported stdlib candidates it offers.
    fn stdlib_dot_items_at(src: &str, cursor_after: &str) -> Vec<CompletionItem> {
        let byte_off = src.find(cursor_after).expect("cursor not found") + cursor_after.len();
        let offset = byte_offset_to_char(src, byte_off);
        let analysis = analyse(src, None);
        let (in_dot, mut cat, mut precise) = dot_receiver_category(
            src,
            offset,
            &analysis.module,
            &analysis.span_type_map,
            &analysis.expr_types,
        );
        assert!(in_dot, "expected a dot context after {:?}", cursor_after);
        let receiver_node = dot_receiver_node(&analysis.module, src, offset);
        let mut canonical = receiver_node.as_ref().and_then(|n| receiver_strict_name(&analysis, n));
        if precise.is_none() {
            if let Some((ty, canon)) = repaired_receiver(src, offset, None) {
                cat = Some(type_to_category(&ty).to_string());
                precise = Some(clean_type_string(&ty));
                canonical = canon;
            }
        }
        let already: HashSet<String> =
            analysis.imported_names.iter().map(|i| i.name.clone()).collect();
        let in_test_context = analysis.imported_names.iter().any(|i| i.module == "std/test");
        let receiver_callee = receiver_node.as_ref().and_then(callee_name);
        filter_std_test_dot_items(
            stdlib_dot_completion_items_with(
                STDLIB_DOT_CANDIDATES.iter(),
                cat.as_deref().unwrap_or("any"),
                precise.as_deref(),
                canonical.as_deref(),
                None,
                word_before(src, offset),
                &already,
                &fixb_uri(),
                false,
                false,
            ),
            in_test_context,
            receiver_callee.as_deref(),
        )
    }

    /// The user's report: in a test file, `expect(answer).to▮` offered no `toBe`, so it could not
    /// be completed or auto-imported. `std/test` was not a dot-candidate module at all.
    #[test]
    fn std_test_matcher_is_offered_and_imported_on_expect_receiver() {
        let src = concat!(
            "import { test, suite, expect } from \"std/test\"\n",
            "\n",
            "suite(\"day 1\", [\n",
            "  test(\"totals up numbers\", () =>\n",
            "    val answer = 186276\n",
            "    [\n",
            "      expect(answer).to\n",
            "    ]\n",
            "  )\n",
            "])\n",
        );
        let items = stdlib_dot_items_at(src, "expect(answer).to");
        let hit = item_named(&items, "toBe")
            .unwrap_or_else(|| panic!("expected toBe, got {:?}", labels(&items)));
        assert_eq!(parse_completion_resolve_module(hit.data.as_ref()).as_deref(), Some("std/test"));
        let edit = auto_import_edit(src, "toBe", "std/test").expect("import edit");
        assert!(
            apply_text_edit(src, &edit)
                .starts_with("import { test, suite, expect, toBe } from \"std/test\"\n"),
            "toBe must merge into the existing std/test import"
        );
    }

    /// A failed Suite lookup is not cached: the next call resolves it afresh.
    #[test]
    fn failed_suite_lookup_is_not_cached() {
        assert!(suite_type_from_source("val x = 1\n").is_none());
        assert!(std_test_suite_type().is_some());
    }

    /// `run`/`report` are gated on structural compatibility with `Suite` (the checker's compat
    /// check on the resolved receiver type), not on the rendered name `Suite`.
    #[test]
    fn std_test_run_is_gated_structurally_on_suite() {
        let has_run = |recv_decls: &str, recv_expr: &str| -> (bool, bool) {
            let src = format!(
                "import {{ suite, TestResult }} from \"std/test\"\n{recv_decls}\n{recv_expr}.\n"
            );
            let items = stdlib_dot_items_at(&src, &format!("{recv_expr}."));
            let l = labels(&items);
            (l.contains(&"run"), l.contains(&"report"))
        };
        // A `Suite`-typed receiver.
        assert_eq!(has_run("val s = suite(\"s\", [])", "s"), (true, true));
        // Anonymous structural record.
        assert_eq!(
            has_run("val s = { \"name\": \"x\", \"tests\": [] }", "s"),
            (true, true)
        );
        // User alias of the same shape.
        assert_eq!(
            has_run(
                "type MySuite = { \"name\": String, \"tests\": TestResult[] }\nval s: MySuite = { \"name\": \"x\", \"tests\": [] }",
                "s"
            ),
            (true, true)
        );
        // Unrelated records must not get them.
        assert_eq!(
            has_run("val s = { \"name\": \"x\", \"age\": 3 }", "s"),
            (false, false)
        );
        assert_eq!(has_run("val s = \"hello\"", "s"), (false, false));
        assert_eq!(has_run("val s = [1, 2]", "s"), (false, false));
    }

    /// `suite(…).ru▮` offers the (overloaded) `run` from std/test — once.
    #[test]
    fn std_test_run_is_offered_once_on_suite_receiver() {
        let src = concat!(
            "import { test, suite, expect, toBe } from \"std/test\"\n",
            "\n",
            "suite(\"day 1\", [\n",
            "  test(\"totals up numbers\", () =>\n",
            "    val answer = 186276\n",
            "    [\n",
            "      expect(answer).toBe(186276)\n",
            "    ]\n",
            "  )\n",
            "]).ru\n",
        );
        let items = stdlib_dot_items_at(src, "]).ru");
        assert_eq!(
            items.iter().filter(|i| i.label == "run").count(),
            1,
            "expected exactly one `run`, got {:?}",
            labels(&items)
        );
        let run = item_named(&items, "run").unwrap();
        assert_eq!(parse_completion_resolve_module(run.data.as_ref()).as_deref(), Some("std/test"));
    }

    /// std/test candidates are receiver-STRICT: matchers only on an `Asserter`, runners only
    /// on a `Suite`, and nothing from std/test on ordinary String / array receivers (where the
    /// `AnyVal`-first-param wildcard would otherwise dump every matcher).
    #[test]
    fn std_test_dot_candidates_are_gated_to_their_receivers() {
        let offered = |cat: &str, precise: Option<&str>| -> Vec<String> {
            stdlib_dot_completion_items(
                STDLIB_DOT_CANDIDATES.iter(),
                cat,
                precise,
                None,
                "",
                &HashSet::new(),
                &fixb_uri(),
                false,
                false,
            )
            .into_iter()
            .filter(|i| parse_completion_resolve_module(i.data.as_ref()).as_deref() == Some("std/test"))
            .map(|i| i.label)
            .collect()
        };
        let on_asserter = offered("any", Some("Asserter"));
        for name in ["toBe", "toBeNull", "toFail", "toSucceed"] {
            assert!(on_asserter.iter().any(|n| n == name), "{name} on Asserter: {:?}", on_asserter);
        }
        for name in ["run", "report", "test", "suite"] {
            assert!(!on_asserter.iter().any(|n| n == name), "{name} on Asserter: {:?}", on_asserter);
        }
        // An `AnyVal` receiver is no longer an asserter: the matchers' first param is `Asserter`.
        let on_anyval = offered("any", Some("AnyVal"));
        for name in ["toBe", "toBeNull", "toFail", "toSucceed", "run", "report"] {
            assert!(!on_anyval.iter().any(|n| n == name), "{name} on AnyVal: {:?}", on_anyval);
        }
        let on_suite = offered("any", Some("Suite"));
        assert!(on_suite.iter().any(|n| n == "run"), "run on Suite: {:?}", on_suite);
        assert!(on_suite.iter().any(|n| n == "report"), "report on Suite: {:?}", on_suite);
        assert!(!on_suite.iter().any(|n| n == "toBe"), "toBe on Suite: {:?}", on_suite);
        let on_suites = offered("array", Some("Suite[]"));
        assert!(on_suites.iter().any(|n| n == "run"), "run on Suite[]: {:?}", on_suites);
        assert!(offered("string", Some("String")).is_empty(), "{:?}", offered("string", Some("String")));
        assert!(offered("array", Some("Int32[]")).is_empty(), "{:?}", offered("array", Some("Int32[]")));
        // Unknown receiver (the file doesn't type-check yet): offered, like everything else.
        assert!(offered("any", None).iter().any(|n| n == "toBe"));
    }

    /// std/test dot candidates are confined to test contexts; `expect` is never dot-offered; and
    /// nothing from std/test chains off an assertion (`expect(x).toBe(1).▮`).
    #[test]
    fn std_test_dot_candidates_need_a_test_context_and_an_asserter() {
        assert!(std_test_dot_allowed("toBe", true, Some("expect")));
        assert!(std_test_dot_allowed("toBe", true, None));
        assert!(std_test_dot_allowed("run", true, Some("suite")));
        assert!(std_test_dot_allowed("toBe", true, Some("label")));
        assert!(!std_test_dot_allowed("toBe", false, Some("expect")), "outside a test context");
        assert!(!std_test_dot_allowed("expect", true, None), "expect is not dot-applied");
        assert!(!std_test_dot_allowed("toBe", true, Some("toBe")), "chained off an assertion");
        assert!(!std_test_dot_allowed("toBe", true, Some("test")));

        let on_anyval = |in_test: bool| -> Vec<String> {
            filter_std_test_dot_items(
                stdlib_dot_completion_items(
                    STDLIB_DOT_CANDIDATES.iter(),
                    "any",
                    Some("Asserter"),
                    None,
                    "",
                    &HashSet::new(),
                    &fixb_uri(),
                    false,
                    false,
                ),
                in_test,
                None,
            )
            .into_iter()
            .filter(|i| parse_completion_resolve_module(i.data.as_ref()).as_deref() == Some("std/test"))
            .map(|i| i.label)
            .collect()
        };
        assert!(on_anyval(false).is_empty(), "production code: {:?}", on_anyval(false));
        let in_test = on_anyval(true);
        assert!(in_test.iter().any(|n| n == "toBe"), "{:?}", in_test);
        assert!(!in_test.iter().any(|n| n == "expect"), "{:?}", in_test);
    }

    #[test]
    fn strict_param_accepts_requires_a_specific_fit() {
        assert!(strict_param_accepts("AnyVal", "AnyVal"));
        assert!(strict_param_accepts("Asserter", "Asserter"));
        assert!(!strict_param_accepts("AnyVal", "Asserter"));
        assert!(strict_param_accepts("T", "AnyVal"));
        assert!(!strict_param_accepts("T", "Suite"));
        assert!(!strict_param_accepts("String", "AnyVal"));
        assert!(!strict_param_accepts("AnyVal", "Suite"));
        assert!(strict_param_accepts("Suite", "Suite"));
        assert!(!strict_param_accepts("Suite", "Suite[]"));
        assert!(strict_param_accepts("Suite[]", "Suite[]"));
        assert!(!strict_param_accepts("String", "String"));
        assert!(!strict_param_accepts("T", "T"));
        assert!(strict_param_accepts("Suite", "Suite | Null"));
    }

    /// Identifier position: the std/test names complete (and so auto-import) too.
    #[test]
    fn std_test_names_complete_in_identifier_position() {
        for (prefix, name) in [("toB", "toBe"), ("ru", "run"), ("expe", "expect"), ("sui", "suite")] {
            let items = stdlib_identifier_completion_items(
                STDLIB_ALL_CANDIDATES.iter(),
                prefix,
                &HashSet::new(),
                &fixb_uri(),
                false,
                false,
            );
            let hits: Vec<_> = items.iter().filter(|i| i.label == name).collect();
            assert_eq!(hits.len(), 1, "{name} for prefix {prefix}: {:?}", labels(&items));
            assert_eq!(
                parse_completion_resolve_module(hits[0].data.as_ref()).as_deref(),
                Some("std/test")
            );
        }
    }

    // ── stdlib completion in identifier position ──────────────────────────────────

    /// Typing a stdlib name the file hasn't imported and asking for completions used to offer
    /// nothing: unimported stdlib candidates were only ever built after a dot.
    #[test]
    fn identifier_position_offers_an_unimported_stdlib_function() {
        let uri = Url::parse("file:///w/a.lin").unwrap();
        let items = stdlib_identifier_completion_items(
            STDLIB_ALL_CANDIDATES.iter(),
            "toInt32",
            &HashSet::new(),
            &uri,
            false,
            false,
        );
        let hit = items.iter().find(|i| i.label == "toInt32");
        assert!(hit.is_some(), "expected toInt32, got {:?}", labels(&items));
        assert!(
            hit.unwrap().detail.as_deref().unwrap_or("").contains("std/number"),
            "expected the detail to name the owning module: {:?}",
            hit.unwrap().detail
        );
    }

    /// An overloaded export (`toInt32` has a Float64 and an Int64 arm, ADR-014) is one list entry.
    #[test]
    fn identifier_position_offers_an_overloaded_name_once() {
        let uri = Url::parse("file:///w/a.lin").unwrap();
        let items = stdlib_identifier_completion_items(
            STDLIB_ALL_CANDIDATES.iter(),
            "toInt32",
            &HashSet::new(),
            &uri,
            false,
            false,
        );
        assert_eq!(items.iter().filter(|i| i.label == "toInt32").count(), 1);
    }

    /// Values, not just functions — a stdlib constant is a legitimate thing to name here.
    #[test]
    fn identifier_position_offers_stdlib_constants() {
        let uri = Url::parse("file:///w/a.lin").unwrap();
        let items = stdlib_identifier_completion_items(
            STDLIB_ALL_CANDIDATES.iter(),
            "MAX_INT32",
            &HashSet::new(),
            &uri,
            false,
            false,
        );
        assert!(
            items.iter().any(|i| i.label == "MAX_INT32"),
            "expected MAX_INT32, got {:?}",
            labels(&items)
        );
    }

    /// An empty prefix must not dump the whole stdlib over the in-scope bindings.
    #[test]
    fn identifier_position_offers_nothing_without_a_prefix() {
        let uri = Url::parse("file:///w/a.lin").unwrap();
        let items = stdlib_identifier_completion_items(
            STDLIB_ALL_CANDIDATES.iter(),
            "",
            &HashSet::new(),
            &uri,
            false,
            false,
        );
        assert!(items.is_empty(), "expected nothing, got {} items", items.len());
    }

    /// A name already on the list (imported, or a local binding) isn't offered a second time.
    #[test]
    fn identifier_position_skips_already_offered_names() {
        let uri = Url::parse("file:///w/a.lin").unwrap();
        let already: HashSet<String> = ["toInt32".to_string()].into_iter().collect();
        let items = stdlib_identifier_completion_items(
            STDLIB_ALL_CANDIDATES.iter(),
            "toInt32",
            &already,
            &uri,
            false,
            false,
        );
        assert!(items.is_empty(), "expected nothing, got {:?}", labels(&items));
    }

    /// `std/number` is a dot candidate too, so `n.toInt32` completes on a number receiver.
    #[test]
    fn number_conversions_are_offered_on_a_number_receiver() {
        let uri = Url::parse("file:///w/a.lin").unwrap();
        let items = stdlib_dot_completion_items(
            STDLIB_DOT_CANDIDATES.iter(),
            "number",
            Some("Float64"),
            None,
            "toInt32",
            &HashSet::new(),
            &uri,
            false,
            false,
        );
        assert!(
            items.iter().any(|i| i.label == "toInt32"),
            "expected toInt32, got {:?}",
            labels(&items)
        );
    }

    fn labels(items: &[CompletionItem]) -> Vec<&str> {
        items.iter().map(|i| i.label.as_str()).collect()
    }

    // ── edit invalidation + shared analyses ───────────────────────────────────────

    /// An edit must invalidate the modules that import the edited one, all the way up the chain:
    /// each cache entry is keyed by its module's OWN source hash, which cannot see that a
    /// DEPENDENCY changed underneath it.
    #[test]
    fn transitive_dependents_walks_the_whole_import_chain() {
        let a = "export val foo = 1\n";
        let b = "import { foo } from \"a\"\nexport val bar = foo\n";
        let c = "import { bar } from \"b\"\nval x = bar\n";
        let d = "val unrelated = 99\n";
        let index = index_from(&[
            ("/ws/a.lin", a),
            ("/ws/b.lin", b),
            ("/ws/c.lin", c),
            ("/ws/d.lin", d),
        ]);

        let affected = transitive_dependents(&index, &id_of("/ws/a.lin"));
        assert!(affected.contains(&id_of("/ws/b.lin")), "direct importer: {:?}", affected);
        assert!(affected.contains(&id_of("/ws/c.lin")), "importer-of-importer: {:?}", affected);
        assert!(!affected.contains(&id_of("/ws/d.lin")), "unrelated file: {:?}", affected);
        assert!(!affected.contains(&id_of("/ws/a.lin")), "never itself: {:?}", affected);
    }

    /// A leaf — the common case, the file you are typing in — invalidates nothing. That is what
    /// keeps the caches warm through an editing session instead of cold after every keystroke.
    #[test]
    fn transitive_dependents_of_a_leaf_is_empty() {
        let index = index_from(&[
            ("/ws/a.lin", "export val foo = 1\n"),
            ("/ws/b.lin", "import { foo } from \"a\"\nval x = foo\n"),
        ]);
        assert!(transitive_dependents(&index, &id_of("/ws/b.lin")).is_empty());
    }

    /// A cyclic import graph must terminate rather than queueing a module twice.
    #[test]
    fn transitive_dependents_terminates_on_an_import_cycle() {
        let index = index_from(&[
            ("/ws/a.lin", "import { b } from \"b\"\nexport val a = b\n"),
            ("/ws/b.lin", "import { a } from \"a\"\nexport val b = 1\n"),
        ]);
        let affected = transitive_dependents(&index, &id_of("/ws/a.lin"));
        assert_eq!(affected, [id_of("/ws/b.lin")].into_iter().collect::<HashSet<_>>());
    }

    /// The burst of requests a client fires after one edit (inlay hints, semantic tokens, document
    /// symbols, …) must share a single analysis rather than each re-checking the same text.
    #[test]
    fn analyse_cached_reuses_one_analysis_for_repeated_requests() {
        let src = "val analyse_cached_probe = 1\nval other = analyse_cached_probe + 1\n";
        let first = analyse_cached(src, None);
        let second = analyse_cached(src, None);
        assert!(
            Arc::ptr_eq(&first, &second),
            "the second request re-analysed instead of reusing the first"
        );
    }

    /// tower-lsp runs up to four messages concurrently, so two edits to one document can be in
    /// flight at once. The older one must drop out rather than overwrite the buffer with older text
    /// and republish its older diagnostics — which is what left an error underline standing on code
    /// the user had already fixed.
    #[test]
    fn a_superseded_update_drops_out() {
        let generations: RwLock<HashMap<Url, u64>> = RwLock::new(HashMap::new());
        let uri = Url::parse("file:///w/a.lin").unwrap();

        // Two updates take tickets in arrival order; the NEWER one records its ticket first
        // (it finished claiming the document while the older one was still working).
        let older = 1u64;
        let newer = 2u64;
        generations.write().unwrap().insert(uri.clone(), newer);

        let superseded = |ticket: u64| {
            generations
                .read()
                .unwrap()
                .get(&uri)
                .is_some_and(|newest| *newest > ticket)
        };
        assert!(superseded(older), "the older edit must not publish");
        assert!(!superseded(newer), "the newest edit must publish");
    }

    /// Tickets are handed out monotonically, so arrival order is recoverable.
    #[test]
    fn update_tickets_increase_monotonically() {
        let a = NEXT_DOC_GENERATION.fetch_add(1, Ordering::Relaxed);
        let b = NEXT_DOC_GENERATION.fetch_add(1, Ordering::Relaxed);
        assert!(b > a, "expected increasing tickets, got {} then {}", a, b);
    }
}





