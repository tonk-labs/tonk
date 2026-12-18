//! Linearizable mailbox for personal invitations. Both databases run the
//! same single-statement CAS, including the proof withdrawal check.
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Snapshot {
    pub revision: u32,
    pub state: String,
}

pub struct Commit<'a> {
    pub space: &'a str,
    pub inviter: &'a str,
    pub expected: u32,
    pub active: &'a str,
    pub state: &'a str,
    /// JSON array of [target CID, eligible revoker DID] pairs.
    pub guards: &'a str,
    pub deadline: u64,
}

pub(super) const LOAD: &str =
    "SELECT revision,state FROM personal_invite WHERE space=?1 AND inviter=?2";

pub(super) const FENCE: &str =
    "INSERT OR IGNORE INTO admission_revocation(target,principal) VALUES (?1,?2)";

pub(super) const DENIED: &str = "
SELECT 1 AS denied FROM json_each(?1) AS guard
JOIN admission_revocation AS revoked
ON revoked.target=json_extract(guard.value,'$[0]')
AND revoked.principal=json_extract(guard.value,'$[1]') LIMIT 1";

pub(super) const SAVE: &str = "
INSERT INTO personal_invite(space,inviter,revision,state)
SELECT ?1,?2,?3+1,?4
WHERE ?3 = COALESCE((SELECT revision FROM personal_invite WHERE space=?1 AND inviter=?2),0)
  AND unixepoch() < ?6
  AND EXISTS (SELECT 1 FROM customer WHERE account=?7 AND status='Active')
  AND EXISTS (SELECT 1 FROM customer WHERE account=?2 AND status='Active')
  AND EXISTS (SELECT 1 FROM subscription WHERE consumer=?1 AND kind='space'
              AND deleted_at IS NULL AND expires_at IS NULL)
  AND NOT EXISTS (
    SELECT 1 FROM json_each(?5) AS guard
    JOIN admission_revocation AS revoked
      ON revoked.target=json_extract(guard.value,'$[0]')
     AND revoked.principal=json_extract(guard.value,'$[1]')
  )
ON CONFLICT(space,inviter) DO UPDATE SET revision=excluded.revision,state=excluded.state";

#[cfg(all(test, feature = "helpers", not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use rusqlite::{Connection, params};

    #[test]
    fn personal_cutoff_survives_restart_and_fences_stale_devices() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let open = || Connection::open(file.path()).unwrap();
        let a = open();
        a.execute_batch("CREATE TABLE customer(account TEXT,status TEXT);
            INSERT INTO customer VALUES ('alice','Active');
            CREATE TABLE subscription(consumer TEXT,kind TEXT,deleted_at INTEGER,expires_at INTEGER);
            INSERT INTO subscription VALUES ('space','space',NULL,NULL);").unwrap();
        a.execute_batch(include_str!("../../migrations/0010_personal_invite.sql"))
            .unwrap();
        let b = open();
        let write = |db: &Connection, rev: u32, state: &str| {
            db.execute(
                SAVE,
                params![
                    "space",
                    "alice",
                    rev,
                    state,
                    r#"[["proof","owner"]]"#,
                    4102444800_i64,
                    "alice"
                ],
            )
            .unwrap()
        };
        assert_eq!(write(&a, 0, "open"), 1);
        assert_eq!(write(&b, 0, "duplicate"), 0);
        assert_eq!(write(&b, 1, "pending"), 1);
        assert_eq!(write(&a, 1, "closed without pending"), 0);
        assert_eq!(write(&a, 2, "frozen"), 1);
        assert_eq!(write(&b, 2, "late claim"), 0);
        drop(a);
        let c = open();
        assert_eq!(
            c.query_row(LOAD, ["space", "alice"], |r| r.get::<_, String>(1))
                .unwrap(),
            "frozen"
        );
        c.execute(FENCE, ["proof", "unrelated"]).unwrap();
        assert_eq!(write(&c, 3, "settled"), 1);
        // Two devices really do attempt to install a successor at once.
        let start = std::sync::Barrier::new(2);
        let race = |label: &str| {
            let db = open();
            start.wait();
            write(&db, 4, label)
        };
        std::thread::scope(|threads| {
            let left = threads.spawn(|| race("first replacement"));
            let right = threads.spawn(|| race("second replacement"));
            assert_eq!(left.join().unwrap() + right.join().unwrap(), 1);
        });
        c.execute_batch(
            "DELETE FROM subscription;
            INSERT INTO subscription VALUES ('space','space',NULL,NULL);",
        )
        .unwrap();
        assert_eq!(
            c.query_row(LOAD, ["space", "alice"], |r| r.get::<_, String>(1))
                .unwrap(),
            "null"
        );
        assert_eq!(write(&b, 5, "old grant"), 0);
        assert_eq!(write(&b, 6, "new mailbox"), 1);
        c.execute(FENCE, ["proof", "owner"]).unwrap();
        assert_eq!(write(&b, 7, "stale signer"), 0);
    }
}
