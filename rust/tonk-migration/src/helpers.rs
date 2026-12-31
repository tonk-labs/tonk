//! What a test makes a space of an earlier release with.

use dialog_corpus::{Cardinality, Changes, Statement, Update};
use dialog_notation::live::Reader;
use dialog_repository::{Branch, MigrateEnv, helpers::arrive};

use crate::MigrationError;
use crate::asked;
use crate::migrate::DOMAIN;
use crate::store::{facts, is_part, valued};

struct Taken(dialog_corpus::Fact);

impl Statement for Taken {
    fn assert(self, update: &mut impl Update) {
        update.associate(self.0.the, self.0.of, self.0.is, Cardinality::Many);
    }

    fn retract(self, update: &mut impl Update) {
        update.dissociate(self.0.the, self.0.of, self.0.is);
    }
}

/// Take from `branch` the facts of `domains`, and forget here that it was of
/// this release, as on a device that joins it.
pub async fn strip<E: MigrateEnv + Reader>(
    branch: &Branch,
    domains: &[&str],
    env: &E,
) -> Result<(), MigrationError> {
    let read = MigrationError::Read;
    let mut away = Changes::new();
    for domain in domains {
        for fact in facts(branch, domain, env).await.map_err(read)? {
            Taken(fact).retract(&mut away);
        }
    }
    if branch.revision().is_some() {
        arrive(branch, env, away).await?;
    }
    asked::forget(branch, env).await.map_err(read)
}

/// Take from `branch` what says that it is of this release, and forget here
/// that it was. Laid out as an earlier release did, it is one of that release.
pub async fn disown<E: MigrateEnv + Reader>(
    branch: &Branch,
    env: &E,
) -> Result<(), MigrationError> {
    let read = MigrationError::Read;
    let mut away = Changes::new();
    for domain in [DOMAIN, "dialog.concept"] {
        for fact in facts(branch, domain, env).await.map_err(read)? {
            // 0.5 marks a command so as well.
            if fact.the.as_str() != "dialog.concept/transient" {
                Taken(fact).retract(&mut away);
            }
        }
    }
    for rule in valued(branch, "dialog.rule/derives", env)
        .await
        .map_err(read)?
    {
        if is_part(&rule) {
            Taken(rule).retract(&mut away);
        }
    }
    if branch.revision().is_some() {
        arrive(branch, env, away).await?;
    }
    let forgotten = asked::forget(branch, env).await;
    forgotten.map_err(read)
}
