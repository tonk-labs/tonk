-- Evidence that a specific signed-in account received a grant. A space can
-- have other holders, including accounts that joined by ordinary passlink.
-- Keep each grant independently so losing one needn't remove the account.
CREATE TABLE membership_grant (
    space TEXT NOT NULL,
    account TEXT NOT NULL REFERENCES customer(account) ON DELETE CASCADE,
    source TEXT NOT NULL CHECK (source IN ('creation', 'email')),
    reference TEXT NOT NULL,
    PRIMARY KEY (space, account, source, reference)
);

-- Capture the beneficiary of a verified creation handoff at registration.
-- Billing can transfer later, so provider cannot identify historical founders.
CREATE TRIGGER record_created_space_member AFTER INSERT ON subscription
WHEN NEW.creation_grant IS NOT NULL
BEGIN
    INSERT INTO membership_grant VALUES (NEW.consumer, NEW.provider, 'creation', NEW.consumer);
END;

CREATE TRIGGER record_claimed_space_member AFTER UPDATE OF completed ON email_invitation
WHEN OLD.completed IS NULL AND NEW.completed IS NOT NULL
BEGIN
    INSERT INTO membership_grant VALUES (NEW.space, NEW.recipient, 'email', NEW.id);
END;

INSERT INTO membership_grant
SELECT i.space, i.recipient, 'email', i.id
FROM email_invitation i JOIN customer c ON c.account = i.recipient
WHERE i.completed IS NOT NULL;

CREATE TRIGGER forget_deleted_space_members AFTER DELETE ON subscription
BEGIN
    DELETE FROM membership_grant WHERE space = OLD.consumer;
END;
