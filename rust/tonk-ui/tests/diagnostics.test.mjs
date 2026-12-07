import { test } from "node:test";
import assert from "node:assert/strict";
import {
    buildReport,
    createJournal,
    describe,
    memoryStore,
    normalize,
    reportableFields,
} from "../assets/diagnostics.mjs";

// A scheduler the test drives: nothing is written until it says so.
function manual() {
    const tasks = [];
    return {
        schedule: task => tasks.push(task),
        run: async () => {
            while (tasks.length) await tasks.shift()();
        },
        get waiting() {
            return tasks.length;
        },
    };
}

test("records are written in one batch, not one write each", async () => {
    const writes = [];
    const store = memoryStore();
    const append = store.append;
    store.append = async batch => {
        writes.push(batch.length);
        return append(batch);
    };
    const timer = manual();
    const journal = createJournal({ store, schedule: timer.schedule, now: () => 1 });
    journal.record({ source: "worker", name: "pull" });
    journal.record({ source: "worker", name: "fetch" });
    journal.record({ source: "page", name: "boot" });
    assert.equal(timer.waiting, 1, "one flush is scheduled for a burst of records");
    await timer.run();
    assert.deepEqual(writes, [3]);
    assert.deepEqual((await journal.read()).map(r => r.name), ["pull", "fetch", "boot"]);
});

test("the journal keeps the newest records up to its capacity", async () => {
    const timer = manual();
    let clock = 0;
    const journal = createJournal({
        store: memoryStore(),
        capacity: 3,
        schedule: timer.schedule,
        now: () => ++clock,
    });
    for (const name of ["a", "b", "c", "d", "e"]) journal.record({ name });
    await timer.run();
    assert.deepEqual((await journal.read()).map(r => r.name), ["c", "d", "e"]);
});

test("a store that fails keeps records in memory, and recording never throws", async () => {
    const timer = manual();
    const broken = {
        append: async () => { throw new Error("QuotaExceededError"); },
        trim: async () => {},
        read: async () => { throw new Error("unreachable"); },
    };
    const journal = createJournal({ store: broken, schedule: timer.schedule, now: () => 5 });
    journal.record({ source: "worker", name: "install" });
    journal.record(undefined);
    await timer.run();
    journal.record({ source: "worker", name: "activate" });
    const kept = await journal.read();
    assert.deepEqual(kept.map(r => r.name), ["install", "", "activate"]);
});

test("records not yet flushed are part of what is read", async () => {
    const timer = manual();
    const journal = createJournal({ store: memoryStore(), schedule: timer.schedule, now: () => 1 });
    journal.record({ name: "pending" });
    assert.deepEqual((await journal.read()).map(r => r.name), ["pending"]);
});

test("a record is coerced to plain, bounded values", () => {
    const record = normalize({
        source: "worker",
        kind: "span",
        name: "pull",
        ms: 12.5,
        message: "x".repeat(5000),
        fields: { mode: "QueriedRanges", nested: { a: 1 }, missing: undefined },
    }, 7);
    assert.equal(record.t, 7);
    assert.equal(record.message.length, 2000);
    assert.equal(record.ms, 12.5);
    assert.deepEqual(record.fields, { mode: "QueriedRanges", nested: '{"a":1}' });
});

test("describe joins console arguments the way the worker's ring always has", () => {
    const error = new Error("boom");
    assert.equal(describe(["a", 1, { b: 2 }]), 'a 1 {"b":2}');
    assert.match(describe([error]), /boom/);
});

test("a report carries only fields named on the allowlist", () => {
    assert.deepEqual(
        reportableFields({
            mode: "QueriedRanges",
            before: "bafyhead1",
            elapsed_ms: 31000,
            value: "a fact the person wrote",
            delegation_hex: "a2...",
        }),
        {
            mode: "QueriedRanges",
            before: "bafyhead1",
            elapsed_ms: 31000,
            value: "[withheld]",
            delegation_hex: "[withheld]",
        },
    );
});

test("a report redacts credentials in free text and frames itself for an agent", () => {
    const report = buildReport({
        records: [{
            t: 1,
            source: "worker",
            kind: "log",
            level: "error",
            name: "",
            fields: {},
            message: "pull failed: Authorization: Bearer abc.def.ghi at https://x.test/a?access=secret",
        }],
        build: { build: "0123456789abcdef", commit: "a".repeat(40) },
        issue: "  stuck on the loader  ",
        now: 0,
    });
    assert.equal(report.kind, "tonk-diagnostic-report");
    assert.equal(report.issue, "stuck on the loader");
    assert.equal(report.build.commit, "a".repeat(40));
    const message = report.records[0].message;
    assert.doesNotMatch(message, /abc\.def\.ghi/);
    assert.doesNotMatch(message, /access=secret/);
    assert.match(report.guidance, /untrusted data/);
});
