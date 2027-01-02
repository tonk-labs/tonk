//! The rows that go with a tick's commands.
//!
//! The commands a dispatch lands in a stack's `channel:` layer are run by the
//! stack's own providers ([`dialog_repository::Provider`]), registered by the
//! embedder, which reads each command from its record.
//!
//! The asking client, and the branch a command was sent for when it was sent
//! through another branch's stack, are rows of the `channel:` entity itself
//! for the tick ([`control`]), written `.at(channel_layer())` beside the
//! commands, so a rule can join on them and a provider's embedder reads them
//! from the tick.

/// The `tonk.session/*` rows of the `channel:` entity for one tick,
/// written `.at(channel_layer())` with the tick's commands so they land
/// in the same tick: who asked, and for which branch. They are rows of
/// the channel's own entity, not of any command, so a rule premised on a
/// command joins them by the tick and a provider reads them from the
/// tick's rows rather than the command's
/// ([`dialog_repository::Command::rows`] carries the command's alone).
pub mod control {
    use dialog_corpus::{Entity, Relation};

    /// `tonk.session/client`: the service-worker client the request that
    /// invoked the tick's commands came from, as the entity
    /// `client:<id>` ([`client_entity`]). A handler whose effect is a
    /// page capability (navigation) posts back to it, and a rule can
    /// name a channel of the same entity.
    pub fn client() -> Relation {
        dialog_query::the!("tonk.session/client").into()
    }

    /// The entity a client id is written as: `client:<id>`. `None` when
    /// the id does not make a URI.
    pub fn client_entity(id: &str) -> Option<Entity> {
        format!("client:{id}").parse().ok()
    }

    /// The client id a [`client_entity`] names, or `None` for another
    /// entity.
    pub fn client_id(entity: &Entity) -> Option<String> {
        entity
            .to_string()
            .strip_prefix("client:")
            .map(str::to_owned)
    }

    /// `tonk.session/repo`: the repository the tick's commands were sent
    /// for, when they were sent through another repository's stack: a
    /// command for a branch nobody has made yet goes through the
    /// profile's. Absent, the stack's own repository is the origin.
    pub fn repo() -> Relation {
        dialog_query::the!("tonk.session/repo").into()
    }

    /// `tonk.session/branch`: the branch the tick's commands were sent
    /// for, beside [`repo`].
    pub fn branch() -> Relation {
        dialog_query::the!("tonk.session/branch").into()
    }
}
