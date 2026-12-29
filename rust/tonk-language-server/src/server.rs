//! The language server itself.
//!
//! Hosts construct a single [`Server`], pump incoming JSON-RPC
//! messages through [`Server::handle_message`], and drain server-
//! initiated notifications via [`Server::take_outbound`] for
//! forwarding back to the client. The server is `!Sync` and meant to
//! live behind whatever locking primitive the host environment
//! provides — `Rc<RefCell<…>>` in single-threaded wasm; `Arc<Mutex<…>>`
//! in a tokio host.

use std::collections::HashMap;

use dialog_notation::{Analyzer, Error};
use lsp_types::{
    CompletionItem, CompletionList, CompletionOptions, CompletionParams, CompletionResponse,
    DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams, Hover,
    HoverParams, HoverProviderCapability, InitializeParams, InitializeResult, PositionEncodingKind,
    PublishDiagnosticsParams, ServerCapabilities, ServerInfo, TextDocumentSyncCapability,
    TextDocumentSyncKind, Uri,
    notification::{Notification as LspNotificationTrait, PublishDiagnostics},
    request::{Completion, HoverRequest, Initialize, Request as LspRequestTrait},
};
use serde_json::Value;

use crate::document;
use crate::env::{EnvProvider, Repo};
use crate::jsonrpc::{Incoming, OutboundNotification, Response, ResponseError};

/// Per-URI document state. Today only the latest text is
/// retained; the version that the client tagged the
/// `didOpen` / `didChange` with flows straight to the
/// matching `publishDiagnostics` and isn't stored. Carrying
/// the version through is what lets `@codemirror/lsp-client`
/// discard diagnostic frames whose ranges no longer match the
/// buffer it's editing.
#[derive(Debug, Clone, Default)]
struct Document {
    text: String,
}

/// LSP language server for Dialog notation documents.
///
/// One instance serves any number of open documents (keyed by `Uri`)
/// over a single message channel. Hosts that want isolation between
/// editor instances should construct one server per channel — there's
/// no global state inside the server, so multiple instances coexist
/// freely.
pub struct Server {
    /// What a document is checked by: the forms dialog has, and the
    /// renderer a view is checked for. What a branch adds is read off the
    /// branch each time, so one serves every branch.
    analyzer: Analyzer,
    /// Open documents, keyed by their LSP `Uri`. The sync model
    /// is "full" — every `didChange` carries the new text, so we
    /// just replace the value.
    documents: HashMap<Uri, Document>,
    /// Server-initiated notifications waiting for the host to forward.
    /// Drained by [`Server::take_outbound`].
    outbound: Vec<OutboundNotification>,
    /// Whether the client has issued `initialize`. Per spec we
    /// shouldn't process most requests until then. We're lenient
    /// today — flag exists so we can tighten later without an API
    /// change.
    initialized: bool,
    /// Set after `shutdown`. Subsequent requests must error per spec.
    shutting_down: bool,
}

impl Server {
    /// A server that checks documents, and views for a page of HTML.
    pub fn new() -> Result<Self, Error> {
        let analyzer = Analyzer::new()?.with_policies(tonk_document::policies());
        Ok(Self {
            analyzer,
            documents: HashMap::new(),
            outbound: Vec::new(),
            initialized: false,
            shutting_down: false,
        })
    }

    /// Drain queued server-to-client notifications. The host calls
    /// this after every `handle_message` and forwards the results
    /// over its push channel (SSE today). Returning `Vec` rather than
    /// an iterator keeps the borrow story simple — the host owns the
    /// vec and can serialize at its leisure.
    pub fn take_outbound(&mut self) -> Vec<OutboundNotification> {
        std::mem::take(&mut self.outbound)
    }

    /// Process one incoming JSON-RPC message. Returns the serialized
    /// response when the message was a request; returns `None` for
    /// notifications and for malformed JSON we couldn't even parse
    /// far enough to extract an `id`. Hosts forward `Some(bytes)`
    /// directly to the client.
    ///
    /// Server-pushed notifications generated as a side effect (e.g.
    /// publishDiagnostics fired by `didChange`) are queued in the
    /// outbound buffer; the host pulls them with `take_outbound`.
    ///
    /// `env` is the host's [`EnvProvider`], passed **per request**
    /// — the language server resolves diagnostics, completion, and
    /// hover against whatever live environment it opens. The
    /// no-host case passes [`crate::NoEnv`].
    pub async fn handle_message(&mut self, raw: &[u8], env: &impl EnvProvider) -> Option<Vec<u8>> {
        let parsed: Incoming = match serde_json::from_slice(raw) {
            Ok(p) => p,
            Err(err) => {
                // No id available — best we can do is drop the message.
                // Real LSP transports treat this as a connection error;
                // we follow suit.
                let _ = err;
                return None;
            }
        };

        match parsed {
            Incoming::Request(req) => {
                let response = self
                    .handle_request(req.id.clone(), &req.method, req.params, env)
                    .await;
                serde_json::to_vec(&response).ok()
            }
            Incoming::Notification(note) => {
                self.handle_notification(&note.method, note.params, env)
                    .await;
                None
            }
            Incoming::Response { .. } => {
                // Server-initiated requests aren't used yet, so any
                // incoming response is a protocol misuse we
                // silently drop.
                None
            }
        }
    }

    async fn handle_request(
        &mut self,
        id: Value,
        method: &str,
        params: Value,
        env: &impl EnvProvider,
    ) -> Response {
        if self.shutting_down && method != "exit" {
            return Response::error(id, ResponseError::internal("server is shutting down"));
        }

        match method {
            Initialize::METHOD => match serde_json::from_value::<InitializeParams>(params) {
                Ok(_init) => {
                    self.initialized = true;
                    let result = InitializeResult {
                        capabilities: server_capabilities(),
                        server_info: Some(ServerInfo {
                            name: env!("CARGO_PKG_NAME").into(),
                            version: Some(env!("CARGO_PKG_VERSION").into()),
                        }),
                    };
                    match serde_json::to_value(result) {
                        Ok(v) => Response::success(id, v),
                        Err(err) => Response::error(id, ResponseError::internal(err.to_string())),
                    }
                }
                Err(err) => Response::error(id, ResponseError::invalid_params(err.to_string())),
            },
            Completion::METHOD => match serde_json::from_value::<CompletionParams>(params) {
                Ok(p) => {
                    let items = self.complete(&p, env).await;
                    let response = CompletionResponse::List(CompletionList {
                        is_incomplete: false,
                        items,
                    });
                    match serde_json::to_value(response) {
                        Ok(v) => Response::success(id, v),
                        Err(err) => Response::error(id, ResponseError::internal(err.to_string())),
                    }
                }
                Err(err) => Response::error(id, ResponseError::invalid_params(err.to_string())),
            },
            HoverRequest::METHOD => match serde_json::from_value::<HoverParams>(params) {
                Ok(p) => {
                    let hover = self.hover(&p, env).await;
                    let value = match hover {
                        Some(h) => serde_json::to_value(h),
                        None => Ok(Value::Null),
                    };
                    match value {
                        Ok(v) => Response::success(id, v),
                        Err(err) => Response::error(id, ResponseError::internal(err.to_string())),
                    }
                }
                Err(err) => Response::error(id, ResponseError::invalid_params(err.to_string())),
            },
            "shutdown" => {
                self.shutting_down = true;
                Response::success(id, Value::Null)
            }
            other => Response::error(id, ResponseError::method_not_found(other)),
        }
    }

    async fn handle_notification(&mut self, method: &str, params: Value, env: &impl EnvProvider) {
        match method {
            "initialized" => {
                // No payload; `initialize` already flipped the flag.
            }
            "exit" => {
                // Host is responsible for actually tearing down the
                // transport; we just record state.
                self.shutting_down = true;
            }
            "textDocument/didOpen" => {
                if let Ok(p) = serde_json::from_value::<DidOpenTextDocumentParams>(params) {
                    let uri = p.text_document.uri;
                    let text = p.text_document.text;
                    let version = p.text_document.version;
                    self.documents
                        .insert(uri.clone(), Document { text: text.clone() });
                    self.publish(uri, &text, Some(version), env).await;
                }
            }
            "textDocument/didChange" => {
                if let Ok(p) = serde_json::from_value::<DidChangeTextDocumentParams>(params) {
                    // Sync model is "full" — the spec says exactly
                    // one change with no `range`; treat any change
                    // shape as full text by taking the last entry.
                    // Tighten when
                    // we move to incremental sync.
                    let Some(last) = p.content_changes.into_iter().last() else {
                        return;
                    };
                    let uri = p.text_document.uri;
                    let version = p.text_document.version;
                    self.documents.insert(
                        uri.clone(),
                        Document {
                            text: last.text.clone(),
                        },
                    );
                    self.publish(uri, &last.text, Some(version), env).await;
                }
            }
            "textDocument/didClose" => {
                if let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(params) {
                    self.documents.remove(&p.text_document.uri);
                }
            }
            _ => {
                // Unknown notification — spec says ignore.
            }
        }
    }

    /// What may be written at the cursor. The character that asked is a
    /// hint: what the cursor is in decides.
    async fn complete(
        &self,
        params: &CompletionParams,
        env: &impl EnvProvider,
    ) -> Vec<CompletionItem> {
        let at = &params.text_document_position;
        let uri = &at.text_document.uri;
        let Some(doc) = self.documents.get(uri) else {
            return Vec::new();
        };
        let opened = open_for(uri, env).await;
        document::complete(&doc.text, at.position, opened.as_ref()).await
    }

    /// What the word under the cursor means, or `None` where nothing is
    /// known of it: the editor shows no tooltip.
    async fn hover(&self, params: &HoverParams, env: &impl EnvProvider) -> Option<Hover> {
        let at = &params.text_document_position_params;
        let uri = &at.text_document.uri;
        let doc = self.documents.get(uri)?;
        let opened = open_for(uri, env).await;
        document::hover(&doc.text, at.position, opened.as_ref()).await
    }

    /// Check `text` and queue a `publishDiagnostics` notification on the
    /// outbound channel. Always emits it, even with nothing to say: that
    /// is how clients learn an error has been *resolved*.
    async fn publish(
        &mut self,
        uri: Uri,
        text: &str,
        version: Option<i32>,
        env: &impl EnvProvider,
    ) {
        let opened = open_for(&uri, env).await;
        let diagnostics = document::diagnostics(&self.analyzer, text, opened.as_ref()).await;
        // Echo the version we just analyzed. `@codemirror/lsp-client`
        // (line 34 of its `diagnostics.ts`) drops frames whose
        // version doesn't match its tracked file version — which is
        // exactly what we want: stale frames must not poison the
        // client's diagnostic state. Omitting the version (which we
        // used to do) made the client apply every frame, including
        // ones whose verdict reflected a prior keystroke — leading
        // to auto-eval skipping the current buffer because
        // `errorCount` was the previous buffer's verdict.
        let params = PublishDiagnosticsParams {
            uri,
            diagnostics,
            version,
        };
        let value = match serde_json::to_value(params) {
            Ok(v) => v,
            Err(_) => return,
        };
        self.outbound
            .push(OutboundNotification::new(PublishDiagnostics::METHOD, value));
    }
}

/// Open the host's live branch for a document URI.
///
/// The URI is parsed to `(repo, branch)` and handed to the
/// host's [`EnvProvider`]. Returns `None` when the URI doesn't
/// name a branch the host knows — completion, hover, and
/// diagnostics then degrade to the document-local sources.
async fn open_for<P: EnvProvider>(uri: &Uri, env: &P) -> Option<P::Opened> {
    let (repo, branch) = parse_repo_branch(uri)?;
    env.open(&repo, &branch).await
}

/// The repo-segment prefix naming the profile-as-repository,
/// mirroring the `profile:<name>` token in the `branch@repo`
/// location grammar the mounting element's `with` already speaks.
const PROFILE_PREFIX: &str = "profile:";

/// Pull `(repo, branch)` out of a
/// `tonk-buffer:///<repo>/<branch>/<cell-suffix>` URI — the shape
/// the editor's `<tonk-code source>` sets.
///
/// A `profile:<name>` repo segment names the profile-as-repository
/// rather than a repository called that; anything else is a named
/// repo. Returns `None` for any other shape.
fn parse_repo_branch(uri: &Uri) -> Option<(Repo, String)> {
    let rest = uri.as_str().strip_prefix("tonk-buffer:///")?;
    // First segment is the repo, second the branch.
    let mut parts = rest.splitn(3, '/');
    let repo = parts.next()?;
    let branch = parts.next()?;
    if repo.is_empty() || branch.is_empty() {
        return None;
    }
    let repo = match repo.strip_prefix(PROFILE_PREFIX) {
        // `profile:` with no name is malformed, not the profile.
        Some("") => return None,
        Some(name) => Repo::Profile(name.to_owned()),
        None => Repo::Named(repo.to_owned()),
    };
    Some((repo, branch.to_owned()))
}

/// Capabilities advertised in the `initialize` response. Kept in one
/// place so future features (completion, hover, etc.) extend a single
/// constant rather than scattering capability flags across handlers.
fn server_capabilities() -> ServerCapabilities {
    ServerCapabilities {
        // Transport is "full text on every change." Cheap for
        // small carry documents; we'll move to incremental when
        // documents grow.
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        // Push diagnostics — we emit `publishDiagnostics` on every
        // change. The pull-diagnostic capability is an alternative
        // mode we don't advertise, so clients won't request it.
        diagnostic_provider: None,
        // We accept UTF-16 positions, which is the LSP default and
        // what `@codemirror/lsp-client` sends. Documenting it here
        // makes the assumption visible.
        position_encoding: Some(PositionEncodingKind::UTF16),
        // What opens a word names what may follow: `(` a form, `:` a
        // relation or a member, `?` a variable. `/` is part of a relation's
        // name, but no letter, so an editor asks again only when told to.
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec!["(".into(), ":".into(), "?".into(), "/".into()]),
            resolve_provider: Some(false),
            ..CompletionOptions::default()
        }),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        // Required by `ServerCapabilities` even for unsupported
        // features — `OneOf::Left(false)` is the canonical
        // "explicitly not supported" form.
        workspace: None,
        ..ServerCapabilities::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `profile:<name>` repo segment names the profile-as-repository,
    /// not a repository spelled that way. The profile lives in its own
    /// namespace on the host, so flattening it to a named repo sent the
    /// host looking for one that does not exist — it opened no branch and
    /// completion on `/inspector` degraded to built-ins only.
    #[dialog_common::test]
    fn it_reads_a_profile_repo_segment_as_the_profile() {
        let uri: Uri = "tonk-buffer:///profile:tonk/main/scratch-0"
            .parse()
            .expect("uri parses");
        assert_eq!(
            parse_repo_branch(&uri),
            Some((Repo::Profile("tonk".to_owned()), "main".to_owned()))
        );
    }

    /// Everything without the prefix is an ordinary named repo — the
    /// `did:key` a space mounts with keeps its colons.
    #[dialog_common::test]
    fn it_reads_a_bare_repo_segment_as_a_named_repo() {
        let uri: Uri = "tonk-buffer:///did:key:zAlice/main/scratch-0"
            .parse()
            .expect("uri parses");
        assert_eq!(
            parse_repo_branch(&uri),
            Some((Repo::Named("did:key:zAlice".to_owned()), "main".to_owned()))
        );
    }

    /// `profile:` with no name is malformed, not a request for the
    /// profile — the seam carries the name, so refuse to invent one.
    #[dialog_common::test]
    fn it_rejects_a_profile_segment_without_a_name() {
        let uri: Uri = "tonk-buffer:///profile:/main/scratch-0"
            .parse()
            .expect("uri parses");
        assert_eq!(parse_repo_branch(&uri), None);
    }
}
