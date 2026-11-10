/* Unit tests for web/machines.js — run with:  node --test tests/web
 * (or `make test-web`). No dependencies beyond Node itself. */
"use strict";

const test = require("node:test");
const assert = require("node:assert/strict");
const M = require("../../web/machines.js");

const ids = (s) => M.strToIds(s);
const id = (s) => ids(s)[0];
const run = (t, ...events) => events.reduce(M.tableReduce, t);
const okTable = (t) => assert.deepEqual(M.tableInvariants(t), []);

/* small deterministic PRNG so failures reproduce */
function rng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/* ------------------------------------------------------------------ */
/* machine helper                                                      */
/* ------------------------------------------------------------------ */

test("describe(): every state of every machine has a transition row", () => {
  const d = M.describe();
  for (const name of ["remote", "cardEntry", "equityQuiz", "sprQuiz"]) {
    assert.ok(d[name].states.length >= 2, name);
    for (const s of d[name].states) assert.ok(Array.isArray(d[name].transitions[s]), `${name}.${s}`);
  }
  assert.deepEqual(d.table.events, M.TABLE_EVENTS);
});

test("an event that is not legal in the current state returns the same object", () => {
  const idle = M.remote.initial();
  assert.equal(M.remote.reduce(idle, { type: "RESOLVE", key: "x", data: 1 }), idle);
  assert.equal(M.remote.reduce(idle, { type: "NO_SUCH_EVENT" }), idle);
  assert.equal(M.remote.reduce(idle, undefined), idle);
  assert.equal(M.remote.can(idle, "RESOLVE"), false);
  assert.equal(M.remote.can(idle, "REQUEST"), true);
  const t = M.tableInitial();
  assert.equal(M.tableReduce(t, { type: "NO_SUCH_EVENT" }), t);
});

/* ------------------------------------------------------------------ */
/* remote                                                              */
/* ------------------------------------------------------------------ */

test("remote: request -> resolve keeps data and the key it belongs to", () => {
  let s = M.remote.initial();
  s = M.remote.reduce(s, { type: "REQUEST", key: "a" });
  assert.equal(s.status, "loading");
  s = M.remote.reduce(s, { type: "RESOLVE", key: "a", data: { v: 1 } });
  assert.deepEqual(s, { status: "ready", key: "a", data: { v: 1 }, dataKey: "a", error: null });
});

test("remote: the latest request wins; late answers are dropped", () => {
  let s = M.remote.initial();
  s = M.remote.reduce(s, { type: "REQUEST", key: "a" });
  s = M.remote.reduce(s, { type: "REQUEST", key: "b" });
  const before = s;
  s = M.remote.reduce(s, { type: "RESOLVE", key: "a", data: "old" });
  assert.equal(s, before, "answer for a superseded request changes nothing");
  s = M.remote.reduce(s, { type: "REJECT", key: "a", error: { code: "X", message: "old" } });
  assert.equal(s, before);
  s = M.remote.reduce(s, { type: "RESOLVE", key: "b", data: "new" });
  assert.equal(s.data, "new");
  /* a second answer once settled is ignored too */
  assert.equal(M.remote.reduce(s, { type: "RESOLVE", key: "b", data: "again" }), s);
});

test("remote: a failure keeps the last good data; a new request clears the error", () => {
  let s = M.remote.initial();
  s = M.remote.reduce(s, { type: "REQUEST", key: "a" });
  s = M.remote.reduce(s, { type: "RESOLVE", key: "a", data: 1 });
  s = M.remote.reduce(s, { type: "REQUEST", key: "b" });
  s = M.remote.reduce(s, { type: "REJECT", key: "b", error: { code: "NETWORK", message: "down" } });
  assert.equal(s.status, "failed");
  assert.equal(s.data, 1);
  assert.equal(s.dataKey, "a");
  assert.equal(s.error.code, "NETWORK");
  s = M.remote.reduce(s, { type: "REQUEST", key: "c" });
  assert.equal(s.error, null);
  assert.equal(M.remote.reduce(s, { type: "RESET" }).status, "idle");
});

test("remoteView: idle / loading / fresh / stale / failed", () => {
  let s = M.remote.initial();
  assert.equal(M.remoteView(s, "a"), "idle");
  s = M.remote.reduce(s, { type: "REQUEST", key: "a" });
  assert.equal(M.remoteView(s, "a"), "loading");
  s = M.remote.reduce(s, { type: "RESOLVE", key: "a", data: 1 });
  assert.equal(M.remoteView(s, "a"), "fresh");
  assert.equal(M.remoteView(s, "b"), "stale");
  s = M.remote.reduce(s, { type: "REQUEST", key: "b" });
  s = M.remote.reduce(s, { type: "REJECT", key: "b", error: { message: "no" } });
  assert.equal(M.remoteView(s, "b"), "failed");
  assert.equal(M.remoteView(s, "a"), "fresh", "back on the inputs we have data for");
  assert.equal(M.remoteView(s, "c"), "stale", "an error about other inputs is not shown");
});

test("calcView: every phase, and what the rows may show", () => {
  let c = M.remote.initial();
  assert.deepEqual(M.calcView(c, "q1"), { phase: "empty", result: null, outdated: false });
  assert.equal(M.calcView(c, null).phase, "blocked");

  c = M.remote.reduce(c, { type: "REQUEST", key: "q1" });
  assert.equal(M.calcView(c, "q1").phase, "loading");
  c = M.remote.reduce(c, { type: "RESOLVE", key: "q1", data: { equity: [50, 50] } });
  assert.deepEqual(M.calcView(c, "q1"), { phase: "fresh", result: { equity: [50, 50] }, outdated: false });

  /* inputs changed: still shown, but flagged */
  const stale = M.calcView(c, "q2");
  assert.equal(stale.phase, "stale");
  assert.equal(stale.outdated, true);
  assert.ok(stale.result);

  /* inputs became invalid: the old numbers must not look current */
  const blocked = M.calcView(c, null);
  assert.equal(blocked.phase, "blocked");
  assert.equal(blocked.outdated, true);

  /* recalculating for new inputs: old rows stay visible, flagged */
  c = M.remote.reduce(c, { type: "REQUEST", key: "q2" });
  assert.deepEqual([M.calcView(c, "q2").phase, M.calcView(c, "q2").outdated], ["loading", true]);

  /* the request failed: rows are hidden while the error is current ... */
  c = M.remote.reduce(c, { type: "REJECT", key: "q2", error: { code: "PLO5_ERR_DUP", message: "duplicate card" } });
  assert.deepEqual(M.calcView(c, "q2"), { phase: "failed", result: null, outdated: true });
  /* ... and come back (flagged) as soon as the inputs move on */
  assert.equal(M.calcView(c, "q3").phase, "stale");
  assert.equal(M.calcView(c, "q1").phase, "fresh");
});

/* ------------------------------------------------------------------ */
/* cardEntry                                                           */
/* ------------------------------------------------------------------ */

test("cardEntry: rank then suit emits the card and returns to idle", () => {
  let s = M.cardEntry.initial();
  let r = M.cardEntryKey(s, "a");
  assert.deepEqual(r, { state: { status: "awaitingSuit", rank: 12 }, card: null });
  r = M.cardEntryKey(r.state, "H");
  assert.equal(r.card, id("Ah"));
  assert.equal(r.state.status, "idle");
});

test("cardEntry: a suit with no rank pending does nothing; a new rank replaces the old", () => {
  const idle = M.cardEntry.initial();
  assert.deepEqual(M.cardEntryKey(idle, "h"), { state: idle, card: null });
  let r = M.cardEntryKey(idle, "K");
  r = M.cardEntryKey(r.state, "9");
  assert.equal(r.state.rank, 7);
  assert.equal(M.cardEntryKey(r.state, "s").card, id("9s"));
});

test("cardEntry: Escape cancels; shortcuts and other keys are not card keys", () => {
  const pending = M.cardEntryKey(M.cardEntry.initial(), "A").state;
  assert.equal(M.cardEntryKey(pending, "Escape").state.status, "idle");
  /* Ctrl+C with a rank pending must not deal a club */
  assert.deepEqual(M.cardEntryKey(pending, "c", { ctrl: true }), { state: pending, card: null });
  assert.deepEqual(M.cardEntryKey(pending, "c", { meta: true }), { state: pending, card: null });
  for (const k of ["Shift", "Tab", "ArrowLeft", "x", " ", "1"])
    assert.deepEqual(M.cardEntryKey(pending, k), { state: pending, card: null }, k);
});

/* ------------------------------------------------------------------ */
/* table                                                               */
/* ------------------------------------------------------------------ */

test("table: initial state is consistent and the cursor starts on P1", () => {
  const t = M.tableInitial();
  okTable(t);
  assert.deepEqual(t.active, { zone: "p", p: 0, i: 0 });
});

test("table: picking cards deals in order — players, then the board", () => {
  let t = M.tableInitial();
  for (const c of ids("AsAhKsKh7c 9s8s7d6h5c")) t = run(t, { type: "PICK_CARD", id: c });
  assert.equal(M.cardsToStr(t.players[0].cards), "AsAhKsKh7c");
  assert.equal(M.cardsToStr(t.players[1].cards), "9s8s7d6h5c");
  assert.deepEqual(t.active, { zone: "b", i: 0 });
  t = run(t, { type: "PICK_CARD", id: id("2c") });
  assert.equal(M.cardsToStr(t.board), "2c");
  okTable(t);
});

test("table: picking a dealt card takes it back and leaves the cursor alone", () => {
  let t = run(M.tableInitial(), { type: "PICK_CARD", id: id("As") }, { type: "PICK_CARD", id: id("Ah") });
  const cursor = t.active;
  t = run(t, { type: "PICK_CARD", id: id("As") });
  assert.deepEqual(t.players[0].cards, [null, id("Ah"), null, null, null]);
  assert.deepEqual(t.active, cursor);
  /* keyboard entry never removes */
  const same = run(t, { type: "PLACE_CARD", id: id("Ah") });
  assert.equal(same, t);
});

test("table: dead cards are their own lane", () => {
  let t = run(M.tableInitial(), { type: "SET_ACTIVE", slot: { zone: "d", i: 6 } });
  t = run(t, { type: "PICK_CARD", id: id("2c") });
  assert.deepEqual(t.active, { zone: "d", i: 7 });
  t = run(t, { type: "PICK_CARD", id: id("2d") });
  assert.equal(t.active, null, "no more dead slots: the cursor rests");
  const full = run(t, { type: "PICK_CARD", id: id("2h") });
  assert.equal(full, t, "nothing to place into");
  okTable(t);
});

test("table: leaving double-board mode cannot hide a card on board B (regression)", () => {
  let t = run(M.tableInitial(),
    { type: "SET_DOUBLE", on: true },
    { type: "SET_ACTIVE", slot: { zone: "b2", i: 0 } },
    { type: "SET_DOUBLE", on: false });
  assert.deepEqual(t.active, { zone: "b", i: 0 }, "cursor moved off the board that is gone");
  t = run(t, { type: "PICK_CARD", id: id("As") });
  assert.deepEqual(t.board2, [null, null, null, null, null]);
  assert.equal(M.cardsToStr(t.board), "As");
  assert.ok(M.usedCards(t).has(id("As")));
  okTable(run(t, { type: "SET_DOUBLE", on: true }));
});

test("table: board B slots are not selectable in single-board mode", () => {
  const t = M.tableInitial();
  assert.equal(run(t, { type: "SET_ACTIVE", slot: { zone: "b2", i: 0 } }), t);
  assert.equal(run(t, { type: "SET_ACTIVE", slot: { zone: "p", p: 5, i: 0 } }), t);
  assert.equal(run(t, { type: "SET_ACTIVE", slot: { zone: "b", i: 9 } }), t);
});

test("table: removing the player under the cursor moves the cursor (regression)", () => {
  let t = run(M.tableInitial(),
    { type: "SET_PLAYER_COUNT", n: 3 },
    { type: "SET_ACTIVE", slot: { zone: "p", p: 2, i: 0 } });
  assert.equal(t.selP, 2);
  t = run(t, { type: "SET_PLAYER_COUNT", n: 2 });
  assert.deepEqual(t.active, { zone: "p", p: 0, i: 0 });
  assert.equal(t.selP, 0);
  okTable(t);
  /* a deck click now lands somewhere instead of vanishing */
  assert.ok(M.usedCards(run(t, { type: "PICK_CARD", id: id("Qs") })).has(id("Qs")));
});

test("table: player count is clamped to 2..6", () => {
  let t = M.tableInitial();
  assert.equal(run(t, { type: "SET_PLAYER_COUNT", n: 1 }), t);
  t = run(t, { type: "SET_PLAYER_COUNT", n: 99 });
  assert.equal(t.players.length, 6);
  assert.equal(run(t, { type: "SET_PLAYER_COUNT", n: 7 }), t);
  okTable(t);
});

test("table: switching a player away from Hand drops the cards and frees the cursor", () => {
  let t = run(M.tableInitial(), { type: "PICK_CARD", id: id("As") });
  assert.deepEqual(t.active, { zone: "p", p: 0, i: 1 });
  t = run(t, { type: "SET_MODE", p: 0, mode: "range" });
  assert.equal(M.usedCards(t).has(id("As")), false);
  assert.deepEqual(t.active, { zone: "p", p: 1, i: 0 }, "next slot that can take a card");
  assert.equal(t.selP, 0);
  t = run(t, { type: "SET_MODE", p: 0, mode: "hand" });
  assert.deepEqual(t.active, { zone: "p", p: 0, i: 0 });
  assert.equal(run(t, { type: "SET_MODE", p: 0, mode: "bogus" }), t);
  okTable(t);
});

test("table: with no hand players the cursor falls to the board", () => {
  const t = run(M.tableInitial(),
    { type: "SET_MODE", p: 0, mode: "random" }, { type: "SET_MODE", p: 1, mode: "range" });
  assert.deepEqual(t.active, { zone: "b", i: 0 });
  assert.deepEqual(run(t, { type: "CLEAR_ALL" }).active, { zone: "b", i: 0 });
});

test("table: range bands and street filters are clamped to 0..100", () => {
  let t = run(M.tableInitial(), { type: "SET_MODE", p: 0, mode: "range" });
  t = run(t, { type: "PATCH_PLAYER", p: 0, patch: { lo: -5, hi: "250" } });
  assert.deepEqual([t.players[0].lo, t.players[0].hi], [0, 100]);
  t = run(t, { type: "PATCH_PLAYER", p: 0, patch: { chain: [{ lo: "", hi: 150 }, { lo: 20, hi: "60" }] } });
  assert.deepEqual(t.players[0].chain, [{ lo: 0, hi: 100 }, { lo: 20, hi: 60 }]);
  okTable(t);
});

test("table: Deal takes the cards from wherever they are", () => {
  let t = M.tableInitial();
  for (const c of ids("AsAhKsKh7c 9s8s7d6h5c 2c3c4c")) t = run(t, { type: "PICK_CARD", id: c });
  t = run(t, { type: "SET_MODE", p: 1, mode: "range" });
  t = run(t, { type: "DEAL_HAND", p: 1, ids: ids("As2c9h9d9c") });
  assert.equal(t.players[1].mode, "hand");
  assert.equal(M.cardsToStr(t.players[1].cards), "As2c9h9d9c");
  assert.equal(t.players[0].cards[0], null, "As was taken from P1");
  assert.equal(t.board[0], null, "2c was taken from the board");
  assert.equal(t.selP, 1);
  okTable(t);
  /* malformed hands are ignored */
  assert.equal(run(t, { type: "DEAL_HAND", p: 1, ids: ids("AsAs9h9d9c") }), t);
  assert.equal(run(t, { type: "DEAL_HAND", p: 1, ids: null }), t);
  assert.equal(run(t, { type: "DEAL_HAND", p: 9, ids: ids("AsKs9h9d9c") }), t);
});

test("table: random boards replace the boards, unless the table moved on", () => {
  let t = M.tableInitial();
  for (const c of ids("AsAhKsKh7c")) t = run(t, { type: "PICK_CARD", id: c });
  const flop = run(t, { type: "SET_BOARDS", dbl: false, board: ids("2c3c4c"), board2: [] });
  assert.equal(M.cardsToStr(flop.board), "2c3c4c");
  okTable(flop);
  /* drawn card was dealt to a player while the request was out */
  assert.equal(run(t, { type: "SET_BOARDS", dbl: false, board: ids("As3c4c"), board2: [] }), t);
  /* mode switched while the request was out */
  assert.equal(run(t, { type: "SET_BOARDS", dbl: true, board: ids("2c3c4c"), board2: ids("5c6c7c") }), t);
  const d = run(t, { type: "SET_DOUBLE", on: true });
  const two = run(d, { type: "SET_BOARDS", dbl: true, board: ids("2c3c4c"), board2: ids("5c6c7d") });
  assert.equal(M.cardsToStr(two.board2), "5c6c7d");
  assert.equal(run(d, { type: "SET_BOARDS", dbl: true, board: ids("2c3c4c"), board2: ids("2c6c7d") }), d);
  okTable(two);
});

test("table: Delete clears the slot under the cursor only", () => {
  let t = run(M.tableInitial(), { type: "PICK_CARD", id: id("As") });
  assert.equal(run(t, { type: "CLEAR_ACTIVE" }), t, "cursor is on an empty slot");
  t = run(t, { type: "SET_ACTIVE", slot: { zone: "p", p: 0, i: 0 } }, { type: "CLEAR_ACTIVE" });
  assert.equal(M.usedCards(t).size, 0);
});

test("table: 20,000 random events never break an invariant", () => {
  const rnd = rng(20260704);
  const pick = (arr) => arr[Math.floor(rnd() * arr.length)];
  const int = (n) => Math.floor(rnd() * n);
  const slot = () => {
    const zone = pick(["p", "b", "b2", "d"]);
    return zone === "p" ? { zone, p: int(7), i: int(6) } : { zone, i: int(9) };
  };
  const hand = () => Array.from({ length: 5 }, () => int(52));
  const event = () => {
    switch (pick(M.TABLE_EVENTS)) {
      case "PICK_CARD": return { type: "PICK_CARD", id: int(54) - 1 };
      case "PLACE_CARD": return { type: "PLACE_CARD", id: int(52) };
      case "CLEAR_ACTIVE": return { type: "CLEAR_ACTIVE" };
      case "SET_ACTIVE": return { type: "SET_ACTIVE", slot: slot() };
      case "SET_PLAYER_COUNT": return { type: "SET_PLAYER_COUNT", n: int(9) };
      case "SET_MODE": return { type: "SET_MODE", p: int(7), mode: pick(["hand", "range", "random", "x"]) };
      case "PATCH_PLAYER": return { type: "PATCH_PLAYER", p: int(7),
        patch: pick([{ lo: int(140) - 20 }, { hi: int(140) - 20 }, { lo: "", hi: "abc" },
                     { chain: [{ lo: int(120), hi: int(120) }, { lo: int(120), hi: int(120) }] }]) };
      case "CLEAR_PLAYER": return { type: "CLEAR_PLAYER", p: int(7) };
      case "CLEAR_ALL": return { type: "CLEAR_ALL" };
      case "SET_DOUBLE": return { type: "SET_DOUBLE", on: rnd() < 0.5 };
      case "DEAL_HAND": return { type: "DEAL_HAND", p: int(7), ids: hand() };
      default: return { type: "SET_BOARDS", dbl: rnd() < 0.5,
        board: hand().slice(0, 3 + int(3)), board2: hand().slice(0, 3 + int(3)) };
    }
  };
  let t = M.tableInitial();
  for (let n = 0; n < 20000; n++) {
    const e = event();
    t = M.tableReduce(t, e);
    const bad = M.tableInvariants(t);
    assert.deepEqual(bad, [], `after event #${n} ${JSON.stringify(e)}`);
  }
});

/* ------------------------------------------------------------------ */
/* streets, distributions, validation, query                           */
/* ------------------------------------------------------------------ */

test("distributionFor mirrors plo5_dist_for (tests/tests.c holds the same table)", () => {
  const d = M.distributionFor;
  assert.equal(d(false, 0, 0), "preflop");
  assert.equal(d(false, 0, 4), "preflop");
  for (const n of [3, 4, 5]) assert.equal(d(false, n, 0), "board");
  for (const n of [1, 2, 6, -1]) assert.equal(d(false, n, 0), null);
  assert.equal(d(true, 0, 0), "preflop");
  assert.equal(d(true, 3, 3), "two-board");
  assert.equal(d(true, 5, 4), "two-board");
  assert.equal(d(true, 3, 0), null);
  assert.equal(d(true, 0, 5), null);
  assert.equal(d(true, 3, 2), null);
  assert.equal(d(true, 1, 4), null);
});

test("streetName", () => {
  assert.deepEqual([0, 1, 2, 3, 4, 5].map(M.streetName), ["preflop", null, null, "flop", "turn", "river"]);
});

const rangeTable = (boardStr, patch) => {
  let t = run(M.tableInitial(), { type: "SET_MODE", p: 0, mode: "range" }, { type: "SET_MODE", p: 1, mode: "random" });
  if (patch) t = run(t, { type: "PATCH_PLAYER", p: 0, patch });
  t = run(t, { type: "SET_ACTIVE", slot: { zone: "b", i: 0 } });
  for (const c of ids(boardStr)) t = run(t, { type: "PICK_CARD", id: c });
  return t;
};

test("chainStages: a filter only narrows on a later street than its own", () => {
  const both = { chain: [{ lo: 0, hi: 50 }, { lo: 0, hi: 60 }] };
  const eff = (boardStr) => M.chainStages(rangeTable(boardStr, both).players[0],
    M.tableContext(rangeTable(boardStr, both))).map((s) => s.effective);
  assert.deepEqual(eff(""), [false, false]);
  assert.deepEqual(eff("Kh7d2s"), [false, false]);
  assert.deepEqual(eff("Kh7d2s9c"), [true, false]);
  assert.deepEqual(eff("Kh7d2s9c3d"), [true, true]);
  /* never in double-board mode */
  const dblT = run(rangeTable("Kh7d2s9c3d", both), { type: "SET_DOUBLE", on: true });
  assert.deepEqual(M.chainStages(dblT.players[0], M.tableContext(dblT)).map((s) => s.effective), [false, false]);
  /* default bands are "not set" */
  const plain = rangeTable("Kh7d2s9c3d");
  assert.deepEqual(M.chainStages(plain.players[0], M.tableContext(plain)).map((s) => s.set), [false, false]);
});

test("playerSpec: the engine's syntax, unchanged", () => {
  const p = M.newPlayer();
  assert.equal(M.playerSpec({ ...p, mode: "random" }, false), "random");
  assert.equal(M.playerSpec({ ...p, cards: ids("AhAdKcKd7c") }, false), "AhAdKcKd7c");
  const r = { ...p, mode: "range", lo: 40, hi: 100 };
  assert.equal(M.playerSpec(r, false), "40-100");
  assert.equal(M.playerSpec({ ...r, chain: [{ lo: 0, hi: 50 }, { lo: 0, hi: 100 }] }, false), "0-50>40-100");
  assert.equal(M.playerSpec({ ...r, chain: [{ lo: 0, hi: 50 }, { lo: 0, hi: 60 }] }, false), "0-50>0-60>40-100");
  assert.equal(M.playerSpec({ ...r, chain: [{ lo: 0, hi: 100 }, { lo: 0, hi: 60 }] }, false), "0-100>0-60>40-100");
  /* chains are single-board only */
  assert.equal(M.playerSpec({ ...r, chain: [{ lo: 0, hi: 50 }, { lo: 0, hi: 60 }] }, true), "40-100");
});

test("validateTable: one code per reason a table cannot be calculated", () => {
  const code = (t, ranks) => { const v = M.validateTable(t, { ranks }); return v && v.code; };
  let t = M.tableInitial();
  assert.equal(code(t, true), "hand-incomplete");
  assert.equal(M.validateTable(t, { ranks: true }).player, 0);
  assert.match(M.validateTable(t, { ranks: true }).message, /^Player 1 needs 5 more cards/);

  for (const c of ids("AsAhKsKh7c 9s8s7d6h5c")) t = run(t, { type: "PICK_CARD", id: c });
  assert.equal(code(t, true), null);
  t = run(t, { type: "PICK_CARD", id: id("2c") });
  assert.equal(code(t, true), "board-incomplete");
  t = run(t, { type: "PICK_CARD", id: id("3c") }, { type: "PICK_CARD", id: id("4c") });
  assert.equal(code(t, true), null);

  let d = run(t, { type: "SET_DOUBLE", on: true }, { type: "SET_ACTIVE", slot: { zone: "b2", i: 0 } },
    { type: "PICK_CARD", id: id("Td") });
  assert.equal(code(d, true), "board2-incomplete");

  assert.equal(code(rangeTable("", { lo: 50, hi: 50 }), true), "range-empty");
  assert.equal(code(rangeTable("Kh7d2s", { chain: [{ lo: 50, hi: 50 }, { lo: 0, hi: 100 }] }), true), "filter-empty");
  assert.equal(code(rangeTable(""), false), "ranks-missing");
  assert.equal(code(rangeTable("Kh7d2s"), false), null, "a board-conditional range needs no preflop table");

  d = run(rangeTable("Kh7d2s"), { type: "SET_DOUBLE", on: true });
  assert.equal(code(d, true), "boards-mixed");
});

test("validateTable: an unknown rank-table state does not block (regression)", () => {
  assert.equal(M.validateTable(rangeTable(""), { ranks: null }), null);
  assert.equal(M.validateTable(rangeTable(""), {}), null);
});

test("validateTable: a hidden street filter cannot block double-board mode (regression)", () => {
  const single = rangeTable("", { chain: [{ lo: 50, hi: 50 }, { lo: 0, hi: 100 }] });
  assert.equal(M.validateTable(single, { ranks: true }).code, "filter-empty");
  const dbl = run(single, { type: "SET_DOUBLE", on: true });
  assert.equal(M.validateTable(dbl, { ranks: true }), null);
});

test("equityQuery: same parameters, same order as before the refactor", () => {
  let t = M.tableInitial();
  for (const c of ids("AsAhKsKh7c 9s8s7d6h5c 2c3c4c")) t = run(t, { type: "PICK_CARD", id: c });
  t = run(t, { type: "SET_ACTIVE", slot: { zone: "d", i: 0 } }, { type: "PICK_CARD", id: id("Td") });
  assert.equal(M.equityQuery(t, { trials: 1000000, maxenum: 200000, buildRanks: true, seed: 3141592 }),
    "players=AsAhKsKh7c%2C9s8s7d6h5c&board=2c3c4c&board2=&dead=Td&double=0" +
    "&trials=1000000&maxenum=200000&buildranks=1&seed=3141592");
  const r = rangeTable("Kh7d2s9c", { lo: 40, hi: 100, chain: [{ lo: 0, hi: 50 }, { lo: 0, hi: 100 }] });
  assert.match(M.equityQuery(r, { trials: 1, maxenum: 0, buildRanks: false, seed: 7 }),
    /^players=0-50%3E40-100%2Crandom&board=Kh7d2s9c&board2=&dead=&double=0&trials=1&maxenum=0&buildranks=0&seed=7$/);
});

/* ------------------------------------------------------------------ */
/* equityQuiz                                                          */
/* ------------------------------------------------------------------ */

const truth = (eq) => ({ equity: [eq, 100 - eq], win: [eq, 0], tie: [0, 0] });

test("parseGuess", () => {
  assert.equal(M.parseGuess("42.5"), 42.5);
  assert.equal(M.parseGuess(" 0 "), 0);
  assert.equal(M.parseGuess("100"), 100);
  for (const bad of ["", "  ", "abc", "-1", "100.1", null, undefined]) assert.equal(M.parseGuess(bad), null);
});

test("equityQuiz: truth first, then the guess — scored once", () => {
  let s = M.equityQuiz.initial({ hero: [] });
  assert.deepEqual([s.status, s.qnum, s.req], ["thinking", 1, 1]);
  s = M.equityQuiz.reduce(s, { type: "TRUTH", req: 1, result: truth(60) });
  assert.equal(s.status, "thinking");
  s = M.equityQuiz.reduce(s, { type: "SUBMIT", guess: 55 });
  assert.equal(s.status, "revealed");
  assert.deepEqual(s.stats, { n: 1, sum: 5, best: 5, worst: 5 });
  /* nothing can score it again */
  const again = [{ type: "SUBMIT", guess: 10 }, { type: "TRUTH", req: 1, result: truth(10) }]
    .reduce(M.equityQuiz.reduce, s);
  assert.equal(again, s);
});

test("equityQuiz: guess first, then the truth — scored once", () => {
  let s = M.equityQuiz.initial({});
  s = M.equityQuiz.reduce(s, { type: "SUBMIT", guess: 30 });
  assert.equal(s.status, "waiting");
  assert.equal(s.stats.n, 0);
  assert.equal(M.equityQuiz.reduce(s, { type: "SUBMIT", guess: 99 }), s, "the guess is locked in");
  s = M.equityQuiz.reduce(s, { type: "TRUTH", req: 1, result: truth(42) });
  assert.equal(s.status, "revealed");
  assert.deepEqual(s.stats, { n: 1, sum: 12, best: 12, worst: 12 });
  assert.equal(M.equityQuiz.reduce(s, { type: "TRUTH", req: 1, result: truth(42) }), s);
});

test("equityQuiz: out-of-range guesses are not accepted", () => {
  const s = M.equityQuiz.initial({});
  for (const g of [-1, 101, NaN, null, undefined])
    assert.equal(M.equityQuiz.reduce(s, { type: "SUBMIT", guess: g }), s);
});

test("equityQuiz: a late answer for an earlier question is dropped", () => {
  let s = M.equityQuiz.initial({ n: 1 });
  s = M.equityQuiz.reduce(s, { type: "DEAL", question: { n: 2 } });
  assert.deepEqual([s.qnum, s.req, s.question], [2, 2, { n: 2 }]);
  assert.equal(M.equityQuiz.reduce(s, { type: "TRUTH", req: 1, result: truth(99) }), s);
  assert.equal(M.equityQuiz.reduce(s, { type: "TRUTH_FAILED", req: 1, error: { message: "x" } }), s);
});

test("equityQuiz: a failed truth request is a state, with a way out (regression)", () => {
  let s = M.equityQuiz.initial({});
  s = M.equityQuiz.reduce(s, { type: "SUBMIT", guess: 50 });
  s = M.equityQuiz.reduce(s, { type: "TRUTH_FAILED", req: 1, error: { code: "NETWORK", message: "down" } });
  assert.equal(s.status, "failed");
  assert.equal(s.error.message, "down");
  assert.equal(s.stats.n, 0);
  /* retry keeps the guess and asks again under a new request number */
  const r = M.equityQuiz.reduce(s, { type: "RETRY" });
  assert.deepEqual([r.status, r.req, r.guess], ["waiting", 2, 50]);
  assert.equal(M.equityQuiz.reduce(r, { type: "TRUTH", req: 1, result: truth(1) }), r);
  assert.equal(M.equityQuiz.reduce(r, { type: "TRUTH", req: 2, result: truth(58) }).stats.sum, 8);
  /* or move on */
  const n = M.equityQuiz.reduce(s, { type: "DEAL", question: {} });
  assert.deepEqual([n.status, n.guess, n.error, n.qnum], ["thinking", null, null, 2]);
  /* failing while still thinking returns to thinking on retry */
  let f = M.equityQuiz.reduce(M.equityQuiz.initial({}), { type: "TRUTH_FAILED", req: 1, error: { message: "x" } });
  assert.equal(M.equityQuiz.reduce(f, { type: "RETRY" }).status, "thinking");
});

test("equityQuiz: stats accumulate across questions", () => {
  let s = M.equityQuiz.initial({});
  const play = (guess, eq) => {
    s = M.equityQuiz.reduce(s, { type: "TRUTH", req: s.req, result: truth(eq) });
    s = M.equityQuiz.reduce(s, { type: "SUBMIT", guess });
    s = M.equityQuiz.reduce(s, { type: "DEAL", question: {} });
  };
  play(50, 52); play(10, 40); play(70, 69);
  assert.deepEqual(s.stats, { n: 3, sum: 33, best: 1, worst: 30 });
  assert.equal(s.qnum, 4);
});

/* ------------------------------------------------------------------ */
/* sprQuiz                                                             */
/* ------------------------------------------------------------------ */

test("sprQuiz: deal -> answer -> reveal, with streaks", () => {
  let s = M.sprQuiz.initial();
  assert.deepEqual([s.status, s.qnum, s.req], ["dealing", 1, 1]);
  assert.equal(M.sprQuiz.reduce(s, { type: "ANSWER", shove: true }), s, "nothing to answer yet");
  s = M.sprQuiz.reduce(s, { type: "DEALT", req: 1, q: { equity: 40, eqNeeded: 35 } });
  assert.equal(s.status, "answering");
  s = M.sprQuiz.reduce(s, { type: "ANSWER", shove: true });
  assert.deepEqual([s.status, s.choice], ["revealed", true]);
  assert.deepEqual(s.stats, { n: 1, right: 1, streak: 1, best: 1 });
  assert.equal(M.sprQuiz.reduce(s, { type: "ANSWER", shove: false }), s, "answered once");

  s = M.sprQuiz.reduce(s, { type: "DEAL" });
  assert.deepEqual([s.status, s.q, s.choice, s.qnum, s.req], ["dealing", null, null, 2, 2]);
  s = M.sprQuiz.reduce(s, { type: "DEALT", req: 2, q: { equity: 30, eqNeeded: 35 } });
  s = M.sprQuiz.reduce(s, { type: "ANSWER", shove: true });
  assert.deepEqual(s.stats, { n: 2, right: 1, streak: 0, best: 1 });
});

test("sprQuiz: equity exactly at the threshold is a stack-off", () => {
  assert.equal(M.sprShouldShove({ equity: 35, eqNeeded: 35 }), true);
  assert.equal(M.sprShouldShove({ equity: 34.99, eqNeeded: 35 }), false);
});

test("sprQuiz: a failed deal is a state you can retry from (regression)", () => {
  let s = M.sprQuiz.initial();
  s = M.sprQuiz.reduce(s, { type: "DEAL_FAILED", req: 1, error: { message: "down" } });
  assert.equal(s.status, "failed");
  assert.equal(M.sprQuiz.can(s, "DEAL"), true);
  s = M.sprQuiz.reduce(s, { type: "DEAL" });
  assert.deepEqual([s.status, s.error, s.req], ["dealing", null, 2]);
  /* the old request answering late changes nothing */
  assert.equal(M.sprQuiz.reduce(s, { type: "DEALT", req: 1, q: {} }), s);
  assert.equal(M.sprQuiz.reduce(s, { type: "DEAL_FAILED", req: 1, error: {} }), s);
});

/* ------------------------------------------------------------------ */
/* random walks: machines never leave their declared states           */
/* ------------------------------------------------------------------ */

test("random walks stay inside the declared states", () => {
  const rnd = rng(8722);
  const pick = (arr) => arr[Math.floor(rnd() * arr.length)];
  const walks = [
    [M.remote, M.remote.initial(), () => pick([
      { type: "REQUEST", key: pick(["a", "b"]) }, { type: "RESOLVE", key: pick(["a", "b"]), data: 1 },
      { type: "REJECT", key: pick(["a", "b"]), error: { message: "x" } }, { type: "RESET" }])],
    [M.cardEntry, M.cardEntry.initial(), () => pick([
      { type: "RANK", rank: Math.floor(rnd() * 13) }, { type: "SUIT" }, { type: "CANCEL" }])],
    [M.equityQuiz, M.equityQuiz.initial({}), () => pick([
      { type: "DEAL", question: {} }, { type: "SUBMIT", guess: rnd() * 100 }, { type: "RETRY" },
      { type: "TRUTH", req: Math.floor(rnd() * 40), result: truth(50) },
      { type: "TRUTH_FAILED", req: Math.floor(rnd() * 40), error: { message: "x" } }])],
    [M.sprQuiz, M.sprQuiz.initial(), () => pick([
      { type: "DEAL" }, { type: "ANSWER", shove: rnd() < 0.5 },
      { type: "DEALT", req: Math.floor(rnd() * 40), q: { equity: rnd() * 100, eqNeeded: 40 } },
      { type: "DEAL_FAILED", req: Math.floor(rnd() * 40), error: { message: "x" } }])],
  ];
  for (const [machine, start, next] of walks) {
    let s = start;
    for (let i = 0; i < 5000; i++) {
      s = machine.reduce(s, next());
      assert.ok(machine.states.includes(s.status), `${machine.name}: ${s.status}`);
    }
  }
  /* quiz bookkeeping stays sane along the way */
  let q = M.equityQuiz.initial({});
  for (let i = 0; i < 5000; i++) {
    const before = q.stats.n;
    q = M.equityQuiz.reduce(q, walks[2][2]());
    assert.ok(q.stats.n - before <= 1);
    if (q.status === "revealed") assert.ok(q.truth && q.guess != null);
    if (q.status === "waiting") assert.ok(q.guess != null && !q.truth);
  }
});
