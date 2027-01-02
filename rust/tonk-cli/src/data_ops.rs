//! Library handlers for the data verbs — the testable core the thin
//! `bin/tonk.rs` handlers call. Each returns rendered stdout; the
//! binary maps errors to exit codes.

use crate::authoring::{self, AuthoringError, ViewKind, check_element, parse_attr_spec};
use crate::auto_sync;
use crate::eval::{self, Options, Source};
use crate::output::Format;
use crate::rows::{Instance, instances, render_instances};
use crate::schema::{self, ConceptInfo, Schema};
use crate::shape::{self, Shape, ShapeError, Texts};
use crate::site::TonkSite;
use crate::views;

pub mod flags;
mod receipt;

/// How a write verb commits and reports.
///
/// The same three switches `tonk eval` has, on every verb that writes, so
/// they are learned once rather than per command. Default is the plain
/// write: commit, sync, and print the matched rows.
#[derive(Debug, Clone, Copy, Default)]
pub struct WriteOptions {
    /// Print the notation document and stop before evaluation.
    pub notation: bool,
    /// Build, analyze, and plan the transaction, then drop it instead of
    /// committing.
    pub dry_run: bool,
    /// Skip the automatic pull-before / push-after.
    pub no_sync: bool,
    /// Print the envelope without the matched rows.
    pub quiet: bool,
}

impl WriteOptions {
    /// The evaluator knobs these imply.
    pub(crate) fn eval(self) -> Options {
        Options {
            format: Format::Notation,
            quiet: self.quiet,
            dry_run: self.dry_run,
            home: None,
        }
    }

    /// Whether to pull before and push after.
    ///
    /// A dry run never syncs: it has no commit to push, and pulling would
    /// move the branch under a command whose whole promise is that it
    /// leaves the branch alone.
    pub(crate) fn sync(self) -> bool {
        !self.dry_run && auto_sync::enabled(self.no_sync)
    }

    /// Label a write's summary line with what actually happened.
    ///
    /// A dry run's summary is otherwise word-for-word the summary of a
    /// committed write, which is the one thing it must not be mistaken
    /// for.
    fn summarize(self, line: impl std::fmt::Display) -> String {
        if self.dry_run {
            format!(
                "dry run — nothing committed
would have {line}"
            )
        } else {
            line.to_string()
        }
    }
}

/// Failure modes shared by the data verbs (`assert`, `retract`,
/// `query`, `get`, `schema_subset`). Each maps onto a CLI exit code via
/// [`Self::exit_code`], mirroring [`crate::eval::EvalError`] and
/// [`crate::invite::InviteError`].
#[derive(Debug, thiserror::Error)]
pub enum DataOpError {
    /// No concept with this name; lists the ones this space defines.
    ///
    /// The list is the author's vocabulary, not the branch's — the
    /// runtime's forty-odd concepts are still addressable, but naming
    /// them here would bury the handful an agent might have meant.
    #[error("no concept named '{name}'; {}", describe_known(known))]
    NoConcept {
        /// The concept name that was looked up.
        name: String,
        /// Names of the concepts this space's author defined.
        known: Vec<String>,
    },
    /// The supersede form of `assert` named an entity that doesn't
    /// currently match the concept (every `with:` field bound).
    /// Closes the validation backdoor: without this, a typo'd
    /// entity would silently mint a partial orphan instance,
    /// bypassing the mint form's required-field check.
    #[error("no {concept} instance at '{entity}'; run `tonk query {concept}` to see what exists")]
    NoInstance {
        /// Concept the entity was checked against.
        concept: String,
        /// The entity reference that didn't resolve.
        entity: String,
    },
    /// The mint form of `assert` was missing one or more required
    /// fields. Rendered like [`DataOpError::Flags`], plus a hint
    /// for the agent who intended the supersede form and forgot
    /// the entity — clap's own message points at the wrong fix.
    #[error("{}\nto update an existing instance, pass the entity before the flags: tonk assert <concept> <entity> --<field> <value>", strip_clap_error_header(.0))]
    MissingRequired(clap::Error),
    /// A name, a field or a value that the concept can't take.
    #[error(transparent)]
    Shape(#[from] ShapeError),
    /// A `--where` that isn't a field and a value.
    #[error("invalid filter '{0}'; expected FIELD=VALUE")]
    BadFilter(String),
    /// A `--field` flag on `concept add` failed to parse (malformed
    /// spec, unknown type, or bad cardinality).
    #[error(transparent)]
    Authoring(#[from] crate::authoring::AuthoringError),
    /// `concept add` named a concept that already exists on the
    /// branch.
    #[error("concept '{name}' already exists; inspect it with `tonk show {name}`")]
    ConceptExists {
        /// The concept name that was already taken.
        name: String,
    },
    /// The underlying eval pipeline failed.
    #[error(transparent)]
    Eval(#[from] crate::eval::EvalError),
    /// A branch read the verb needed before writing failed.
    #[error("{0}")]
    Read(String),
    /// The raw CLI flags for `assert` failed clap's
    /// dynamically-built parse: an unknown `--flag` or a bad value
    /// for the arg's type. Display text mirrors clap's own rendered
    /// error (its usage line already enumerates the concept's real
    /// flags), minus clap's own `"error: "` header — every other
    /// `DataOpError` variant's `Display` is header-free, and callers
    /// that print `"error: {err}"` (matching every other data-verb
    /// handler in `bin/tonk.rs`) would otherwise get a doubled
    /// header.
    #[error("{}", strip_clap_error_header(.0))]
    Flags(clap::Error),
    /// The supersede form of `assert` was called with no `--field
    /// value` pairs at all — asserting against an existing entity
    /// with nothing to change would commit nothing.
    #[error("assert with an entity needs at least one --field to change")]
    NoFields,
    /// I/O, schema read, or repo-not-found failure.
    #[error("{0}")]
    Io(String),
}

/// Render the tail of [`DataOpError::NoConcept`]: the concepts this
/// space defines, or — on a space that defines none yet — the command
/// that defines the first one. "known concepts: " followed by nothing
/// reads as a listing failure rather than as an empty space.
fn describe_known(known: &[String]) -> String {
    if known.is_empty() {
        "this space defines no concepts yet; add one with \
         `tonk concept add <name> --field <field>:<type>:<cardinality>`"
            .to_string()
    } else {
        format!("concepts in this space: {}", known.join(", "))
    }
}

/// Strip clap's own `"error: "` header off a rendered
/// [`clap::Error`], leaving the usage/help body intact. Used by
/// [`DataOpError::Flags`]'s `Display` impl — see that variant's doc
/// comment for why.
fn strip_clap_error_header(e: &clap::Error) -> String {
    let rendered = e.to_string();
    match rendered.strip_prefix("error: ") {
        Some(rest) => rest.to_string(),
        None => rendered,
    }
}

impl crate::Coded for DataOpError {
    /// CLI exit code for this failure mode.
    fn exit_code(&self) -> crate::ExitCode {
        match self {
            DataOpError::NoConcept { .. }
            | DataOpError::Io(_)
            | DataOpError::NoInstance { .. }
            | DataOpError::ConceptExists { .. }
            | DataOpError::Read(_) => crate::ExitCode::IoError,
            // A bad field/value, or a rejected flag parse, is an
            // analysis-level rejection, not an I/O failure.
            DataOpError::Shape(_)
            | DataOpError::BadFilter(_)
            | DataOpError::Flags(_)
            | DataOpError::NoFields
            | DataOpError::MissingRequired(_)
            | DataOpError::Authoring(_) => crate::ExitCode::AnalyzeError,
            DataOpError::Eval(e) => e.exit_code(),
        }
    }
}

/// Look up a user-defined concept by name, or build a
/// [`DataOpError::NoConcept`] enriched with every concept name
/// actually on the branch. Shared by every data verb that takes a
/// `<concept>` argument.
pub async fn require_concept(site: &TonkSite, concept: &str) -> Result<ConceptInfo, DataOpError> {
    let schema = Schema::read(site)
        .await
        .map_err(|e| DataOpError::Io(e.to_string()))?;
    if let Some(info) = schema.find(concept)? {
        return Ok(info);
    }
    let known = schema.list().into_iter().map(|known| known.shape.name);
    Err(DataOpError::NoConcept {
        name: concept.to_string(),
        known: known
            .filter(|name| !schema::is_system_concept(name))
            .collect(),
    })
}

/// Render one concept's schema subset — same notation as bare
/// `tonk show --notation`, filtered — or the enumerating [`DataOpError::NoConcept`].
/// The human field/type table this replaces lives in
/// `tonk assert <concept> --help`, where the flags are.
pub async fn schema_subset(site: &TonkSite, concept: &str) -> Result<String, DataOpError> {
    let info = require_concept(site, concept).await?;
    schema::render_one(site, &info)
        .await
        .map_err(|error| DataOpError::Io(error.to_string()))
}

/// The instances `doc`, a question of `shape`, finds.
async fn run_read(
    site: &TonkSite,
    doc: String,
    shape: &Shape,
) -> Result<Vec<Instance>, DataOpError> {
    let outcome = eval::run_against_site(site, Source::Written(doc), Options::default()).await?;
    instances(shape, &outcome.response.matches_after)
        .map_err(|error| DataOpError::Read(error.to_string()))
}

/// `found` as the verb prints it.
fn printed(found: &[Instance], json: bool, concept: &str) -> Result<String, DataOpError> {
    let format = if json { Format::Json } else { Format::Notation };
    render_instances(found, format, concept)
        .map_err(|error| DataOpError::Io(format!("output rendering failed: {error}")))
}

/// Query every instance of `concept`, with every field bound —
/// reads are queries in dialog. Rendered as notation by default,
/// or as JSON when `json` is `true`.
pub async fn query(site: &TonkSite, concept: &str, json: bool) -> Result<String, DataOpError> {
    query_filtered(site, concept, json, &[]).await
}

/// Query instances matching every typed equality filter.
pub async fn query_filtered(
    site: &TonkSite,
    concept: &str,
    json: bool,
    filters: &[String],
) -> Result<String, DataOpError> {
    let info = require_concept(site, concept).await?;
    let mut pairs = Vec::new();
    for filter in filters {
        let (field, value) = filter
            .split_once('=')
            .filter(|(field, _)| !field.is_empty())
            .ok_or_else(|| DataOpError::BadFilter(filter.clone()))?;
        pairs.push((field.to_string(), value.to_string()));
    }
    let found = run_read(site, info.shape.query(None, &pairs)?, &info.shape).await?;
    printed(&found, json, concept)
}

/// Fetch a single instance of `concept` by `entity`, with every
/// field bound. Rendered as notation by default, or as JSON when
/// `json` is `true`.
pub async fn get(
    site: &TonkSite,
    concept: &str,
    entity: &str,
    json: bool,
) -> Result<String, DataOpError> {
    let info = require_concept(site, concept).await?;
    let found = run_read(site, info.shape.query(Some(entity), &[])?, &info.shape).await?;
    printed(&found, json, concept)
}

/// Assert claims against `concept` — dialog's one write operation.
/// With `entity: None`, mints a new instance: every non-optional
/// field is required (`all_required=true`), so a partial mint fails
/// clap's required-argument check before anything is built. With
/// `entity: Some(_)`, asserts superseding claims on that entity:
/// every field is optional, but the entity must already match the
/// concept — checked first, so a bad entity
/// surfaces as [`DataOpError::NoInstance`] instead of silently
/// minting a partial orphan. Only once that holds does at least
/// one field need to be supplied, or the call is rejected as
/// [`DataOpError::NoFields`].
///
/// A `--help` anywhere in `argv` is not an error: it returns
/// `Ok(help_text)` so the caller prints it and exits successfully —
/// the mint form renders required markers, the entity form renders
/// everything optional. A missing required field on the mint form
/// maps to [`DataOpError::MissingRequired`], whose display hints
/// the supersede form; any other flag rejection is
/// [`DataOpError::Flags`].
///
/// Commits sync to the upstream like `tonk eval` (pull-before /
/// push-after; `--no-sync` or `TONK_NO_SYNC` opts out).
///
/// `--dry-run`, `--no-sync` and `--quiet` are parsed out of `argv` by the
/// concept's own dynamic command rather than declared statically, because
/// everything after `<CONCEPT>` reaches this function raw — see
/// [`flags::parse_field_flags`].
pub async fn assert_op(
    site: &TonkSite,
    concept: &str,
    entity: Option<&str>,
    argv: &[String],
) -> Result<String, DataOpError> {
    let info = require_concept(site, concept).await?;
    let all_required = entity.is_none();
    let parsed = match flags::parse_field_flags(&info, concept, argv, all_required) {
        Ok(parsed) => parsed,
        Err(e) if e.kind() == clap::error::ErrorKind::DisplayHelp => return Ok(e.to_string()),
        Err(e) if all_required && e.kind() == clap::error::ErrorKind::MissingRequiredArgument => {
            return Err(DataOpError::MissingRequired(e));
        }
        Err(e) => return Err(DataOpError::Flags(e)),
    };
    let (pairs, write) = (parsed.pairs, parsed.write);
    let shape = &info.shape;
    let entity = match entity {
        Some(entity) => {
            let found = run_read(site, shape.query(Some(entity), &[])?, shape).await?;
            if found.is_empty() {
                return Err(DataOpError::NoInstance {
                    concept: concept.into(),
                    entity: entity.into(),
                });
            }
            if pairs.is_empty() {
                return Err(DataOpError::NoFields);
            }
            entity.to_string()
        }
        None if shape.command => return send(site, shape, &pairs, write, parsed.json).await,
        None => shape.mint(&pairs)?,
    };
    let doc = shape.assert(&entity, &pairs)?;
    if write.notation {
        return Ok(doc);
    }
    let (outcome, sync) =
        auto_sync::run_eval_with_report(site, Source::Written(doc), write.eval(), write.sync())
            .await?;
    receipt::render(
        site,
        receipt::Request {
            shape,
            concept,
            entity: &entity,
            new: all_required,
            pairs: &pairs,
            write,
            json: parsed.json,
        },
        outcome,
        sync,
    )
    .await
}

/// Send the command `shape` with `pairs`. It leaves no instance to read back:
/// what it did is what the rules that act on it wrote.
async fn send(
    site: &TonkSite,
    shape: &Shape,
    pairs: &[(String, String)],
    write: WriteOptions,
    json: bool,
) -> Result<String, DataOpError> {
    let doc = shape.send(pairs)?;
    if write.notation {
        return Ok(doc);
    }
    let (outcome, sync) =
        auto_sync::run_eval_with_report(site, Source::Written(doc), write.eval(), write.sync())
            .await?;
    receipt::sent(&shape.name, write, json, outcome, sync)
}

/// Retract one field, or the whole instance, from `entity`. A
/// retraction is itself an assertion — a claim invalidating an old
/// one — not a deletion. With `field: Some(f)`, retracts `f`
/// (validated against `concept`'s fields first, enumerating the
/// valid ones on a miss); on a field of many values this retracts
/// every one. With `field: None`, retracts them all.
///
/// Commits sync to the upstream like `tonk eval` (pull-before /
/// push-after; `TONK_NO_SYNC` opts out).
pub async fn retract(
    site: &TonkSite,
    concept: &str,
    entity: &str,
    field: Option<&str>,
    write: WriteOptions,
) -> Result<String, DataOpError> {
    let info = require_concept(site, concept).await?;
    let doc = info.shape.retract(entity, field)?;
    if write.notation {
        return Ok(doc);
    }
    let outcome =
        auto_sync::run_eval(site, Source::Written(doc), write.eval(), write.sync()).await?;
    let line = match field {
        Some(f) => write.summarize(format_args!("retracted {f} from {entity}")),
        None => write.summarize(format_args!("retracted {entity}")),
    };
    Ok(format!("{line}\n{}", outcome.stdout))
}

/// Author a new concept: parse every raw `--field field:type:card`
/// flag ([`parse_attr_spec`]), reject a name already on the branch
/// ([`DataOpError::ConceptExists`]), then declare it ([`shape::declare`])
/// via the same auto-sync pattern as `assert_op`/`retract`. The concept and
/// its fields resolve by name immediately afterward — `tonk assert <name>
/// --help` shows the typed flags.
pub async fn concept_add(
    site: &TonkSite,
    name: &str,
    attrs: &[String],
    description: Option<&str>,
    write: WriteOptions,
) -> Result<String, DataOpError> {
    let attrs = attrs
        .iter()
        .map(|raw| parse_attr_spec(raw))
        .collect::<Result<Vec<_>, _>>()?;
    let doc = shape::declare(name, description, &attrs)?;
    let held = Schema::read(site)
        .await
        .map_err(|e| DataOpError::Io(e.to_string()))?;
    // Neither its name nor that of a field may be taken: a name stands for
    // one relation, and every use of one given two is refused.
    if held.find(name)?.is_some() {
        return Err(DataOpError::ConceptExists { name: name.into() });
    }
    if let Some(taken) = held.taken_by(&doc) {
        return Err(DataOpError::ConceptExists { name: taken });
    }
    if write.notation {
        return Ok(doc);
    }
    let outcome =
        auto_sync::run_eval(site, Source::Written(doc), write.eval(), write.sync()).await?;
    Ok(format!(
        "{line}\nnext: tonk assert {name} --help\n{stdout}",
        line = write.summarize(format_args!(
            "asserted concept {name} ({n} fields)",
            n = attrs.len()
        )),
        stdout = outcome.stdout
    ))
}

/// Whether the name a space opens by, `tonk/space`, refers to nothing yet or
/// to the page a new space shows. `tonk view add` gives such a space a home,
/// and leaves one that somebody set.
async fn home_is_unset(site: &TonkSite) -> Result<bool, DataOpError> {
    let home = views::entity_for_name(site, "tonk/space")
        .await
        .map_err(|error| DataOpError::Read(error.to_string()))?;
    Ok(home.is_none_or(|home| home.as_str() == "xyz.tonk/blank:"))
}

/// The document that makes `models` the home, in place of the one there is.
pub(crate) async fn home_document(
    site: &TonkSite,
    schema: &Schema,
    models: &[String],
) -> Result<String, DataOpError> {
    let mut pages = Vec::new();
    for model in models {
        let Some(info) = schema.find(model)? else {
            let known = schema.list().into_iter().map(|known| known.shape.name);
            return Err(DataOpError::NoConcept {
                name: model.clone(),
                known: known
                    .filter(|name| !schema::is_system_concept(name))
                    .collect(),
            });
        };
        pages.push((model.as_str(), info.shape.full));
    }
    let pages: Vec<(&str, &str)> = pages.iter().map(|(name, full)| (*name, &**full)).collect();
    let before = drawn_by(site, authoring::SPACE_HOME_VIEW).await?;
    Ok(authoring::home(&pages, &before))
}

/// The rules that draw the view `relation` now, for a document that draws it
/// another way to uninstall.
async fn drawn_by(site: &TonkSite, relation: &str) -> Result<Vec<String>, DataOpError> {
    let rules = views::rules_of(site, relation)
        .await
        .map_err(|error| DataOpError::Read(error.to_string()))?;
    Ok(rules.iter().map(ToString::to_string).collect())
}

/// Put one or more concepts' directories on the space home: validate
/// every model exists first ([`require_concept`], so a typo'd name
/// fails before anything is asserted), then author and commit the
/// page ([`authoring::home`]) the name `tonk/space` then refers to. Safe to
/// re-run; each call replaces the home wholesale.
pub async fn home(
    site: &TonkSite,
    models: &[String],
    write: WriteOptions,
) -> Result<String, DataOpError> {
    let schema = Schema::read(site)
        .await
        .map_err(|e| DataOpError::Io(e.to_string()))?;
    let doc = home_document(site, &schema, models).await?;
    if write.notation {
        return Ok(doc);
    }
    let outcome =
        auto_sync::run_eval(site, Source::Written(doc), write.eval(), write.sync()).await?;
    let did = site.repository.did();
    Ok(format!(
        "{}\nlive at /space/{did}/\n{}",
        write.summarize(format_args!("set the home to {}", models.join(", "))),
        outcome.stdout
    ))
}

/// Draw `concept`: `template` is a form of markup, `[:li ?title]`, whose
/// `?name`s are the fields of those names. It takes the place of the view of
/// that kind there was. When the space home is unset (a fresh repo still
/// showing the blank page, or nothing published at all), the concept is
/// auto-surfaced onto the home so an agent's first view build actually lands
/// somewhere visible; an explicitly-set home is left alone.
pub async fn view_add(
    site: &TonkSite,
    model: &str,
    kind: ViewKind,
    template: &str,
    set_home: bool,
    write: WriteOptions,
) -> Result<String, DataOpError> {
    let info = require_concept(site, model).await?;
    if template.trim().is_empty() {
        return Err(AuthoringError::EmptyTemplate.into());
    }
    let auto_surface = !set_home && kind.can_auto_surface() && home_is_unset(site).await?;
    let surface_home = set_home || auto_surface;
    let mut doc = String::new();
    for rule in drawn_by(site, &info.shape.drawn(kind.facet())).await? {
        doc.push_str(&format!("(uninstall {rule})\n"));
    }
    doc.push_str(&info.shape.view(kind.facet(), template)?);
    if surface_home {
        let schema = Schema::read(site)
            .await
            .map_err(|e| DataOpError::Io(e.to_string()))?;
        doc.push_str(&home_document(site, &schema, &[model.to_string()]).await?);
    }
    if write.notation {
        return Ok(doc);
    }
    let outcome =
        auto_sync::run_eval(site, Source::Written(doc), write.eval(), write.sync()).await?;
    let mut out = format!(
        "{}\n",
        write.summarize(format_args!(
            "asserted the {} view of {model}",
            kind.facet()
        ))
    );
    out.push_str(&outcome.stdout);
    if surface_home {
        let did = site.repository.did();
        out.push_str(&format!(
            "\n{}\nlive at /space/{did}/\n",
            write.summarize(format_args!("set the home to {model}"))
        ));
    } else {
        out.push_str("home unchanged; use --home or `tonk space home <concept>`\n");
    }
    Ok(out)
}

/// Author a custom element, described as `description`, with the texts
/// `authored`.
///
/// Each text is a fact of its own on the element's entity, so authoring
/// `connected` alone on a tag that has a `disconnected` leaves that one. The
/// tag is a name that refers to the entity, which is how the browser finds
/// the definition, on first sight of the tag.
pub async fn element_add(
    site: &TonkSite,
    tag: &str,
    description: &str,
    authored: Texts<'_>,
    write: WriteOptions,
) -> Result<String, DataOpError> {
    check_element(tag, description, &authored)?;
    let doc = shape::element(tag, Some(description), authored);
    if write.notation {
        return Ok(doc);
    }
    let outcome =
        auto_sync::run_eval(site, Source::Written(doc), write.eval(), write.sync()).await?;
    let named: Vec<&str> = authored
        .methods
        .iter()
        .map(|(key, _)| key.as_str())
        .collect();
    let mut out = format!(
        "{}\n",
        write.summarize(format_args!(
            "authored {n} method{s} on <{tag}>: {list}",
            n = named.len(),
            s = if named.len() == 1 { "" } else { "s" },
            list = named.join(", "),
        ))
    );
    out.push_str(&outcome.stdout);
    out.push_str(&format!(
        "\nuse it in any view as <{tag}>; the browser resolves it by name on first render\n"
    ));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[dialog_common::test]
    fn it_names_the_concepts_a_space_defines() {
        assert_eq!(
            describe_known(&["page".to_string(), "note".to_string()]),
            "concepts in this space: page, note"
        );
    }

    #[dialog_common::test]
    fn it_points_at_concept_add_when_a_space_defines_none() {
        let described = describe_known(&[]);
        assert!(
            described.starts_with("this space defines no concepts yet"),
            "{described}"
        );
        assert!(described.contains("tonk concept add"), "{described}");
    }
}
