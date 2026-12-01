import assert from "node:assert/strict";
import test from "node:test";
import { installPasslinkCopy } from "../assets/passlink-copy.mjs";

function hub() {
    const listeners = new Map();
    const frame = { contentWindow: {} };
    const writes = [];
    const saved = { account: "owner", space: "space", target: "target", backup: { sealed: [1] } };
    let assertions = 0;
    const page = {
        addEventListener: (name, listener) => listeners.set(name, listener),
        location: { pathname: "/" },
        document: { querySelector: () => frame },
        fetch: async () => ({ ok: true, json: async () => ({ ...saved }) }),
        tonkIdentity: { recoverPasslink: async () => { assertions++; return "https://example.org/#bearer"; } },
        navigator: { userActivation: { isActive: true }, clipboard: { writeText: text => writes.push(text) } }
    };
    installPasslinkCopy(page);
    async function copy(source = frame.contentWindow) {
        let status;
        await listeners.get("message")({
            data: { type: "tonk-copy-passlink", space: "space", target: "target" },
            ports: [{ postMessage: result => { status = result; }, close() {} }],
            origin: "null", source
        });
        return status;
    }
    return { page, saved, copy, writes, assertions: () => assertions };
}

test("repeated Copy uses one assertion, and a new document recovers independently", async () => {
    for (const client of [hub(), hub()]) {
        assert.equal(await client.copy(), "copied");
        assert.equal(await client.copy(), "copied");
        assert.deepEqual(client.writes, Array(2).fill("https://example.org/#bearer"));
        assert.equal(client.assertions(), 1);
    }
});

test("detached frames, missing activation, and withdrawn links cannot copy", async () => {
    const client = hub();
    assert.equal(await client.copy({}), "failed");
    client.page.navigator.userActivation.isActive = false;
    assert.equal(await client.copy(), "failed");
    assert.equal(client.assertions(), 0);
    client.page.navigator.userActivation.isActive = true;
    assert.equal(await client.copy(), "copied");
    client.page.fetch = async () => ({ ok: false });
    assert.equal(await client.copy(), "failed");
    assert.equal(client.writes.length, 1);
});

test("switching accounts during the assertion discards the recovered URL", async () => {
    const client = hub();
    client.page.tonkIdentity.recoverPasslink = async () => {
        client.saved.account = "other";
        return "https://example.org/#bearer";
    };
    assert.equal(await client.copy(), "failed");
    assert.deepEqual(client.writes, []);
});
