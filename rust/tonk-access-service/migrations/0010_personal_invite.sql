-- One serialization point per (space, inviting account). Never delete or
-- decrement a revision: cached devices must not win an ABA race.
CREATE TABLE personal_invite (
    space TEXT NOT NULL,
    inviter TEXT NOT NULL,
    revision INTEGER NOT NULL,
    state TEXT NOT NULL,
    PRIMARY KEY (space, inviter)
);

-- Synchronous fence ahead of eventual propagation to the permit index.
CREATE TABLE admission_revocation (
    target TEXT NOT NULL,
    principal TEXT NOT NULL,
    PRIMARY KEY (target, principal)
);
