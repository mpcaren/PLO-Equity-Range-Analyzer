/* PLO5 Equity Lab — explicit state machines for the web UI.
 *
 * Everything the UI can be "in the middle of" is modelled here as a named
 * state with a transition table, instead of being implied by a handful of
 * booleans, nulls and refs spread over components.
 *
 * Rules of this file:
 *   - pure: no React, no DOM, no fetch, no timers, no Math.random. State in,
 *     state out. The components in app.js do the I/O and feed events in.
 *   - an event that is not listed for the current state is ignored and the
 *     SAME state object is returned (so React skips the re-render).
 *   - loads as a plain <script> (window.PLO5Machines) and as a CommonJS
 *     module (tests/web/machines.test.js runs it under `node --test`).
 *
 * Machines (PLO5Machines.describe() returns this as data):
 *
 *   remote       idle -REQUEST-> loading -RESOLVE-> ready
 *                                loading -REJECT--> failed
 *                any  -REQUEST-> loading            (latest request wins)
 *     one async request/response slot: equity calculation, engine status,
 *     pct->hand lookup, equity->hand finder. Keeps the last good payload and
 *     the key it was computed for, so "is what I show still current?" is a
 *     comparison (see remoteView / calcView), never a separate flag.
 *
 *   cardEntry    idle -RANK-> awaitingSuit -SUIT-> idle   (emits a card)
 *                             awaitingSuit -CANCEL-> idle
 *     the two-keystroke card shortcut ("A" then "H" = Ah).
 *
 *   equityQuiz   thinking -SUBMIT-> waiting -TRUTH-> revealed
 *                thinking -SUBMIT-> revealed            (truth already in)
 *                thinking|waiting -TRUTH_FAILED-> failed -RETRY-> thinking|waiting
 *                any -DEAL-> thinking
 *     a guess is scored exactly once: on the transition into `revealed`.
 *
 *   sprQuiz      dealing -DEALT-> answering -ANSWER-> revealed
 *                dealing -DEAL_FAILED-> failed
 *                any -DEAL-> dealing
 *
 *   table        not a status machine but a reducer with invariants
 *     (tableInvariants): players, both boards, dead cards, the active slot
 *     and the Deal target change together in one step, so the cursor can
 *     never point at a slot that is not on screen and a card can never be
 *     in two places.
 */
(function (root, factory) {
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  else root.PLO5Machines = api;
})(typeof globalThis !== "undefined" ? globalThis : this, function () {
  "use strict";

  /* ---------------------------------------------------------------- */
  /* Machine helper                                                    */
  /* ---------------------------------------------------------------- */

  /* spec.on[status][EVENT] = (state, event) => nextState.
   * spec.on["*"] holds events accepted in every state. */
  function defineMachine(spec) {
    const anyState = spec.on["*"] || {};
    const states = spec.states;
    const handlerFor = (status, type) =>
      (spec.on[status] && spec.on[status][type]) || anyState[type] || null;
    return {
      name: spec.name,
      states,
      initial: spec.initial,
      /* is `type` a legal event in `state`? */
      can: (state, type) => !!handlerFor(state.status, type),
      reduce(state, event) {
        const h = event && handlerFor(state.status, event.type);
        if (!h) return state;
        const next = h(state, event);
        return next == null ? state : next;
      },
      /* { status: [event types accepted there] } — the table as data */
      transitions() {
        const out = {};
        for (const s of states)
          out[s] = [...new Set([...Object.keys(spec.on[s] || {}), ...Object.keys(anyState)])].sort();
        return out;
      },
    };
  }

  /* ---------------------------------------------------------------- */
  /* Cards (same encoding as the engine: id = rank*4 + suit)           */
  /* ---------------------------------------------------------------- */

  const RANKS = "23456789TJQKA";
  const SUITS = "cdhs";
  const HAND_SLOTS = 5, BOARD_SLOTS = 5, DEAD_SLOTS = 8;
  const MIN_PLAYERS = 2, MAX_PLAYERS = 6;

  const idToStr = (id) => RANKS[id >> 2] + SUITS[id & 3];
  const cardsToStr = (arr) => arr.filter((c) => c != null).map(idToStr).join("");

  /* "AhKd 7c" -> [50, 45, 20]; null when any card does not parse */
  function strToIds(s) {
    const out = [];
    const t = String(s == null ? "" : s).replace(/[\s,]/g, "");
    for (let i = 0; i + 1 < t.length; i += 2) {
      const r = RANKS.indexOf(t[i].toUpperCase());
      const u = SUITS.indexOf(t[i + 1].toLowerCase());
      if (r < 0 || u < 0) return null;
      out.push(r * 4 + u);
    }
    return out;
  }

  const emptyRow = (n) => Array(n).fill(null);
  const clampPct = (v) => Math.max(0, Math.min(100, Number(v) || 0));
  const isCardId = (id) => Number.isInteger(id) && id >= 0 && id < 52;

  /* ---------------------------------------------------------------- */
  /* remote: one async request/response slot                           */
  /* ---------------------------------------------------------------- */

  const REMOTE_IDLE = Object.freeze({ status: "idle", key: null, data: null, dataKey: null, error: null });

  const remote = defineMachine({
    name: "remote",
    states: ["idle", "loading", "ready", "failed"],
    initial: () => REMOTE_IDLE,
    on: {
      "*": {
        /* start (or supersede) a request; the last good data is kept */
        REQUEST: (s, e) => ({ ...s, status: "loading", key: e.key, error: null }),
        RESET: () => REMOTE_IDLE,
      },
      loading: {
        /* answers for anything but the request in flight are dropped */
        RESOLVE: (s, e) => (e.key !== s.key ? s
          : { status: "ready", key: s.key, data: e.data, dataKey: s.key, error: null }),
        REJECT: (s, e) => (e.key !== s.key ? s
          : { ...s, status: "failed", error: e.error || { code: "ERROR", message: "request failed" } }),
      },
    },
  });

  /* How does the slot relate to the request the UI wants right now?
   *   idle | loading | fresh | stale | failed
   * "failed" only while the failure is about `wantKey` — an error for
   * inputs the user has since changed is no longer worth showing. */
  function remoteView(state, wantKey) {
    if (state.status === "loading") return "loading";
    if (state.status === "failed" && state.key === wantKey) return "failed";
    if (state.data == null) return "idle";
    return state.dataKey === wantKey ? "fresh" : "stale";
  }

  /* The equity calculation as the player rows should present it.
   * `query` is the request the current table would send, or null when the
   * table is not computable (validateTable returned a problem).
   *
   *   phase     loading | blocked | failed | fresh | stale | empty
   *   result    the payload to show in the rows (null = show none)
   *   outdated  true when `result` does not describe the current inputs
   */
  function calcView(calc, query) {
    const has = calc.data != null;
    let phase;
    if (calc.status === "loading") phase = "loading";
    else if (query == null) phase = "blocked";
    else if (calc.status === "failed" && calc.key === query) phase = "failed";
    else if (!has) phase = "empty";
    else phase = calc.dataKey === query ? "fresh" : "stale";
    return {
      phase,
      result: has && phase !== "failed" ? calc.data : null,
      outdated: has && calc.dataKey !== query,
    };
  }

  /* ---------------------------------------------------------------- */
  /* cardEntry: rank key, then suit key                                */
  /* ---------------------------------------------------------------- */

  const ENTRY_IDLE = Object.freeze({ status: "idle", rank: null });

  const cardEntry = defineMachine({
    name: "cardEntry",
    states: ["idle", "awaitingSuit"],
    initial: () => ENTRY_IDLE,
    on: {
      idle: {
        RANK: (s, e) => ({ status: "awaitingSuit", rank: e.rank }),
      },
      awaitingSuit: {
        RANK: (s, e) => (e.rank === s.rank ? s : { status: "awaitingSuit", rank: e.rank }),
        SUIT: () => ENTRY_IDLE,
        CANCEL: () => ENTRY_IDLE,
      },
    },
  });

  /* Feed one keydown into the machine.
   * Returns { state, card } where card is the completed card id or null.
   * Shortcuts with Ctrl/Meta/Alt are never card keys (Ctrl+C must not
   * deal a club). */
  function cardEntryKey(state, key, mods) {
    if (mods && (mods.ctrl || mods.meta || mods.alt)) return { state, card: null };
    if (key === "Escape") return { state: cardEntry.reduce(state, { type: "CANCEL" }), card: null };
    if (typeof key !== "string" || key.length !== 1) return { state, card: null };
    const suit = SUITS.indexOf(key.toLowerCase());
    if (suit >= 0) {
      if (state.status !== "awaitingSuit") return { state, card: null };
      return { state: cardEntry.reduce(state, { type: "SUIT" }), card: state.rank * 4 + suit };
    }
    const rank = RANKS.indexOf(key.toUpperCase());
    if (rank >= 0) return { state: cardEntry.reduce(state, { type: "RANK", rank }), card: null };
    return { state, card: null };
  }

  /* ---------------------------------------------------------------- */
  /* table: players, boards, dead cards, cursor                        */
  /* ---------------------------------------------------------------- */

  const PLAYER_MODES = ["hand", "range", "random"];

  const newPlayer = () => ({
    mode: "hand",
    cards: emptyRow(HAND_SLOTS),
    lo: 0, hi: 100,
    /* street-narrowing filters: [0] = flop, [1] = turn; 0-100 = off */
    chain: [{ lo: 0, hi: 100 }, { lo: 0, hi: 100 }],
  });

  /* A slot is { zone: "p", p, i } (player p's hand), or { zone, i } with
   * zone "b" (board / board A), "b2" (board B) or "d" (dead cards). */
  const tableInitial = () => ({
    players: [newPlayer(), newPlayer()],
    board: emptyRow(BOARD_SLOTS),
    board2: emptyRow(BOARD_SLOTS),
    dead: emptyRow(DEAD_SLOTS),
    dbl: false,                         /* double board, split pot */
    active: { zone: "p", p: 0, i: 0 },  /* cursor: next card lands here; null = nowhere */
    selP: 0,                            /* target of the tools' "Deal" buttons */
  });

  const ZONE_ROW = { b: "board", b2: "board2", d: "dead" };
  const ZONE_LEN = { b: BOARD_SLOTS, b2: BOARD_SLOTS, d: DEAD_SLOTS };

  /* can a card be put into this slot right now? */
  function slotUsable(t, s) {
    if (!s || !Number.isInteger(s.i) || s.i < 0) return false;
    if (s.zone === "p")
      return Number.isInteger(s.p) && s.p >= 0 && s.p < t.players.length &&
             t.players[s.p].mode === "hand" && s.i < HAND_SLOTS;
    if (s.zone === "b2") return t.dbl && s.i < BOARD_SLOTS;
    if (s.zone === "b" || s.zone === "d") return s.i < ZONE_LEN[s.zone];
    return false;
  }

  const sameSlot = (a, b) =>
    !!a && !!b && a.zone === b.zone && a.i === b.i && (a.zone !== "p" || a.p === b.p);

  function slotCard(t, s) {
    return s.zone === "p" ? t.players[s.p].cards[s.i] : t[ZONE_ROW[s.zone]][s.i];
  }

  function withSlot(t, s, id) {
    if (s.zone === "p")
      return { ...t, players: t.players.map((pl, pi) => (pi !== s.p ? pl
        : { ...pl, cards: pl.cards.map((c, j) => (j === s.i ? id : c)) })) };
    const row = ZONE_ROW[s.zone];
    return { ...t, [row]: t[row].map((c, j) => (j === s.i ? id : c)) };
  }

  /* every card currently on the table */
  function usedCards(t) {
    const used = new Set();
    for (const p of t.players) if (p.mode === "hand") for (const c of p.cards) if (c != null) used.add(c);
    for (const c of t.board) if (c != null) used.add(c);
    if (t.dbl) for (const c of t.board2) if (c != null) used.add(c);
    for (const c of t.dead) if (c != null) used.add(c);
    return used;
  }

  function withoutCards(t, ids) {
    const drop = (row) => (row.some((c) => c != null && ids.has(c))
      ? row.map((c) => (c != null && ids.has(c) ? null : c)) : row);
    return {
      ...t,
      players: t.players.map((p) => {
        const cards = drop(p.cards);
        return cards === p.cards ? p : { ...p, cards };
      }),
      board: drop(t.board), board2: drop(t.board2), dead: drop(t.dead),
    };
  }

  /* deal order: hand players' slots, board A, then board B (double) */
  function dealOrder(t) {
    const order = [];
    t.players.forEach((p, pi) => {
      if (p.mode === "hand") for (let i = 0; i < HAND_SLOTS; i++) order.push({ zone: "p", p: pi, i });
    });
    for (let i = 0; i < BOARD_SLOTS; i++) order.push({ zone: "b", i });
    if (t.dbl) for (let i = 0; i < BOARD_SLOTS; i++) order.push({ zone: "b2", i });
    return order;
  }

  /* first empty slot after `from` in deal order (from = null: from the
   * start). Dead cards are their own lane: the cursor stays among them. */
  function nextEmpty(t, from) {
    if (from && from.zone === "d") {
      for (let i = from.i + 1; i < DEAD_SLOTS; i++) if (t.dead[i] == null) return { zone: "d", i };
      return null;
    }
    const order = dealOrder(t);
    const idx = from ? order.findIndex((o) => sameSlot(o, from)) : -1;
    for (let k = idx + 1; k < order.length; k++)
      if (slotCard(t, order[k]) == null) return order[k];
    return null;
  }

  /* keep the cursor on a slot that exists */
  const fixActive = (t) => (t.active == null || slotUsable(t, t.active) ? t
    : { ...t, active: nextEmpty(t, null) });

  function placeCard(t, id) {
    if (!slotUsable(t, t.active)) return t;
    const placed = withSlot(t, t.active, id);
    return {
      ...placed,
      selP: t.active.zone === "p" ? t.active.p : t.selP,
      active: nextEmpty(placed, t.active),
    };
  }

  const padRow = (ids, n) => emptyRow(n).map((_, i) => (ids[i] == null ? null : ids[i]));

  const TABLE_HANDLERS = {
    /* deck click: a card already on the table is taken back, any other
     * card goes to the cursor, which then advances in deal order */
    PICK_CARD(t, e) {
      if (!isCardId(e.id)) return t;
      if (usedCards(t).has(e.id)) return withoutCards(t, new Set([e.id]));
      return placeCard(t, e.id);
    },
    /* keyboard entry: like PICK_CARD but never removes */
    PLACE_CARD(t, e) {
      if (!isCardId(e.id) || usedCards(t).has(e.id)) return t;
      return placeCard(t, e.id);
    },
    /* Delete / Backspace */
    CLEAR_ACTIVE(t) {
      if (!slotUsable(t, t.active) || slotCard(t, t.active) == null) return t;
      return withSlot(t, t.active, null);
    },
    SET_ACTIVE(t, e) {
      const s = e.slot;
      if (!slotUsable(t, s)) return t;
      const active = s.zone === "p" ? { zone: "p", p: s.p, i: s.i } : { zone: s.zone, i: s.i };
      return { ...t, active, selP: s.zone === "p" ? s.p : t.selP };
    },
    SET_PLAYER_COUNT(t, e) {
      const n = Math.max(MIN_PLAYERS, Math.min(MAX_PLAYERS, Math.trunc(Number(e.n))));
      if (!Number.isFinite(n) || n === t.players.length) return t;
      const players = t.players.slice(0, n);
      while (players.length < n) players.push(newPlayer());
      return fixActive({ ...t, players, selP: t.selP >= n ? 0 : t.selP });
    },
    SET_MODE(t, e) {
      if (!t.players[e.p] || !PLAYER_MODES.includes(e.mode)) return t;
      const players = t.players.map((pl, pi) => (pi !== e.p ? pl
        : { ...pl, mode: e.mode, cards: e.mode === "hand" ? pl.cards : emptyRow(HAND_SLOTS) }));
      const next = { ...t, players, selP: e.p };
      return e.mode === "hand" ? { ...next, active: { zone: "p", p: e.p, i: 0 } } : fixActive(next);
    },
    /* range band / street filters; values are clamped to 0..100 */
    PATCH_PLAYER(t, e) {
      const pl = t.players[e.p];
      if (!pl || !e.patch) return t;
      const patch = {};
      if ("lo" in e.patch) patch.lo = clampPct(e.patch.lo);
      if ("hi" in e.patch) patch.hi = clampPct(e.patch.hi);
      if (Array.isArray(e.patch.chain))
        patch.chain = [0, 1].map((i) => {
          const c = e.patch.chain[i] || pl.chain[i];
          return { lo: clampPct(c.lo), hi: clampPct(c.hi) };
        });
      return { ...t, players: t.players.map((p, pi) => (pi === e.p ? { ...p, ...patch } : p)) };
    },
    CLEAR_PLAYER(t, e) {
      const pl = t.players[e.p];
      if (!pl) return t;
      const players = t.players.map((p, pi) => (pi === e.p ? { ...p, cards: emptyRow(HAND_SLOTS) } : p));
      return fixActive({ ...t, players, active: pl.mode === "hand" ? { zone: "p", p: e.p, i: 0 } : t.active });
    },
    CLEAR_ALL(t) {
      const cleared = {
        ...t,
        players: t.players.map((p) => ({ ...p, cards: emptyRow(HAND_SLOTS) })),
        board: emptyRow(BOARD_SLOTS), board2: emptyRow(BOARD_SLOTS), dead: emptyRow(DEAD_SLOTS),
      };
      return { ...cleared, active: nextEmpty(cleared, null) };
    },
    /* board B only exists in double mode: leaving it empties the board
     * and moves a cursor that was on it over to board A */
    SET_DOUBLE(t, e) {
      const on = !!e.on;
      if (on === t.dbl) return t;
      if (on) return { ...t, dbl: true };
      return {
        ...t, dbl: false, board2: emptyRow(BOARD_SLOTS),
        active: t.active && t.active.zone === "b2" ? { zone: "b", i: 0 } : t.active,
      };
    },
    /* tools' "Deal Pn": give player p these five cards, taking them from
     * wherever they currently are */
    DEAL_HAND(t, e) {
      const ids = e.ids;
      if (!t.players[e.p] || !Array.isArray(ids) || ids.length !== HAND_SLOTS ||
          !ids.every(isCardId) || new Set(ids).size !== HAND_SLOTS) return t;
      const freed = withoutCards(t, new Set(ids));
      const next = {
        ...freed,
        players: freed.players.map((pl, pi) => (pi === e.p ? { ...pl, mode: "hand", cards: [...ids] } : pl)),
        selP: e.p,
      };
      const onDealt = next.active && next.active.zone === "p" && next.active.p === e.p;
      return onDealt || !slotUsable(next, next.active)
        ? { ...next, active: nextEmpty(next, { zone: "p", p: e.p, i: HAND_SLOTS - 1 }) } : next;
    },
    /* random flop/turn/river. The boards were drawn against the table as
     * it was when the request left, so the event is dropped if it no
     * longer fits (mode switched, or a drawn card was dealt meanwhile). */
    SET_BOARDS(t, e) {
      const b1 = e.board, b2 = t.dbl ? e.board2 : [];
      const okRow = (r) => Array.isArray(r) && r.length <= BOARD_SLOTS && r.every(isCardId);
      if (!okRow(b1) || !okRow(b2) || !!e.dbl !== t.dbl) return t;
      const incoming = [...b1, ...b2];
      if (new Set(incoming).size !== incoming.length) return t;
      const held = usedCards({ ...t, board: [], board2: [] });
      if (incoming.some((c) => held.has(c))) return t;
      return { ...t, board: padRow(b1, BOARD_SLOTS), board2: padRow(b2, BOARD_SLOTS) };
    },
  };

  const TABLE_EVENTS = Object.keys(TABLE_HANDLERS);

  function tableReduce(t, event) {
    const h = event && TABLE_HANDLERS[event.type];
    return h ? h(t, event) : t;
  }

  /* What must always be true of a table. Returns the violated rules
   * (empty array = consistent). Used by the tests after every event. */
  function tableInvariants(t) {
    const bad = [];
    if (t.players.length < MIN_PLAYERS || t.players.length > MAX_PLAYERS) bad.push("player count out of 2..6");
    const seen = new Set();
    const see = (c, where) => {
      if (c == null) return;
      if (!isCardId(c)) bad.push(`bad card id in ${where}`);
      else if (seen.has(c)) bad.push(`card ${idToStr(c)} is in two places (${where})`);
      seen.add(c);
    };
    t.players.forEach((p, pi) => {
      if (!PLAYER_MODES.includes(p.mode)) bad.push(`player ${pi + 1} has unknown mode`);
      if (p.cards.length !== HAND_SLOTS) bad.push(`player ${pi + 1} does not have 5 slots`);
      if (p.mode !== "hand" && p.cards.some((c) => c != null)) bad.push(`non-hand player ${pi + 1} holds cards`);
      p.cards.forEach((c) => see(c, `player ${pi + 1}`));
      for (const v of [p.lo, p.hi, p.chain[0].lo, p.chain[0].hi, p.chain[1].lo, p.chain[1].hi])
        if (!(v >= 0 && v <= 100)) bad.push(`player ${pi + 1} has a percentile outside 0..100`);
    });
    if (t.board.length !== BOARD_SLOTS || t.board2.length !== BOARD_SLOTS || t.dead.length !== DEAD_SLOTS)
      bad.push("board/dead rows have the wrong length");
    t.board.forEach((c) => see(c, "board"));
    t.board2.forEach((c) => see(c, "board B"));
    t.dead.forEach((c) => see(c, "dead"));
    if (!t.dbl && t.board2.some((c) => c != null)) bad.push("board B holds cards in single-board mode");
    if (t.active != null && !slotUsable(t, t.active)) bad.push("cursor is on a slot that cannot take a card");
    if (!(t.selP >= 0 && t.selP < t.players.length)) bad.push("Deal target is not a current player");
    return bad;
  }

  /* ---------------------------------------------------------------- */
  /* Streets, distributions, validation, the request                   */
  /* ---------------------------------------------------------------- */

  const STREET_BY_COUNT = { 0: "preflop", 3: "flop", 4: "turn", 5: "river" };

  /* name of a board with n cards; null while it is incomplete (1-2) */
  const streetName = (n) => STREET_BY_COUNT[n] || null;

  /* Which strength distribution percentiles refer to. Mirrors
   * plo5_dist_for() in src/plo5.h — keep the two in step.
   *   "preflop" | "board" | "two-board" | null (finish the board(s) first) */
  function distributionFor(dbl, nb, nb2) {
    const ok = (n) => n === 0 || (n >= 3 && n <= 5);
    if (!dbl) return !ok(nb) ? null : nb === 0 ? "preflop" : "board";
    if (!ok(nb) || !ok(nb2)) return null;
    if (nb === 0 && nb2 === 0) return "preflop";
    return nb > 0 && nb2 > 0 ? "two-board" : null;
  }

  /* board facts derived from a table */
  function tableContext(t) {
    const boardStr = cardsToStr(t.board);
    const board2Str = t.dbl ? cardsToStr(t.board2) : "";
    const nb = boardStr.length / 2, nb2 = board2Str.length / 2;
    return {
      dbl: t.dbl, nb, nb2, boardStr, board2Str,
      deadStr: cardsToStr(t.dead),
      street: streetName(nb),             /* board A */
      street2: t.dbl ? streetName(nb2) : null,
      dist: distributionFor(t.dbl, nb, nb2),
    };
  }

  const bandSet = (b) => b.lo > 0 || b.hi < 100;

  /* The two street filters of a range player, and whether each one does
   * anything on the current board. A filter only narrows on a LATER
   * street than its own (the flop filter needs a turn or river board),
   * and never in double-board mode.
   *   [{ street, lo, hi, set, empty, effective }, ...]  (flop, turn) */
  function chainStages(player, ctx) {
    return [["flop", 3], ["turn", 4]].map(([street, len], i) => {
      const b = player.chain[i];
      const set = bandSet(b);
      return { street, lo: b.lo, hi: b.hi, set, empty: b.hi <= b.lo,
               effective: set && !ctx.dbl && ctx.nb > len };
    });
  }

  /* the engine's player syntax: cards, "random", "lo-hi", or a chain
   * "flop>turn>final" */
  function playerSpec(p, dbl) {
    if (p.mode === "random") return "random";
    if (p.mode === "range") {
      const [f, t] = p.chain;
      let s = "";
      if (!dbl && bandSet(t)) s = `${f.lo}-${f.hi}>${t.lo}-${t.hi}>`;
      else if (!dbl && bandSet(f)) s = `${f.lo}-${f.hi}>`;
      return s + `${p.lo}-${p.hi}`;
    }
    return cardsToStr(p.cards);
  }

  /* Why the table cannot be calculated, or null when it can.
   *   { code, message, player }   player = 0-based index or null
   * opts.ranks: true / false = preflop rank table present / missing;
   *             null = not known yet (do not block on a guess) */
  function validateTable(t, opts) {
    const ranks = opts && "ranks" in opts ? opts.ranks : null;
    const ctx = tableContext(t);
    const problem = (code, message, player) => ({ code, message, player: player == null ? null : player });
    if (ctx.nb === 1 || ctx.nb === 2)
      return problem("board-incomplete", `Board${t.dbl ? " A" : ""} needs 3, 4 or 5 cards (or none)`);
    if (t.dbl && (ctx.nb2 === 1 || ctx.nb2 === 2))
      return problem("board2-incomplete", "Board B needs 3, 4 or 5 cards (or none)");
    for (let i = 0; i < t.players.length; i++) {
      const p = t.players[i];
      if (p.mode === "hand") {
        const n = p.cards.filter((c) => c != null).length;
        if (n < HAND_SLOTS)
          return problem("hand-incomplete",
            `Player ${i + 1} needs ${HAND_SLOTS - n} more card${n === HAND_SLOTS - 1 ? "" : "s"} — click the deck or type e.g. A then H for A♥`, i);
      } else if (p.mode === "range") {
        if (p.hi <= p.lo) return problem("range-empty", `Player ${i + 1}: empty range`, i);
        /* filters are hidden (and unused) in double-board mode */
        if (!t.dbl && chainStages(p, ctx).some((s) => s.empty))
          return problem("filter-empty", `Player ${i + 1}: empty street filter`, i);
        if (ctx.dist === "preflop" && ranks === false)
          return problem("ranks-missing", "Preflop ranges need the rank table (plo5calc --gen-ranks)", i);
        if (t.dbl && ctx.dist == null)
          return problem("boards-mixed", "Double-board ranges need both boards set (or both empty)", i);
      }
    }
    return null;
  }

  /* /api/equity query string for a (valid) table */
  function equityQuery(t, opts) {
    const ctx = tableContext(t);
    return new URLSearchParams({
      players: t.players.map((p) => playerSpec(p, t.dbl)).join(","),
      board: ctx.boardStr, board2: ctx.board2Str, dead: ctx.deadStr,
      double: t.dbl ? 1 : 0,
      trials: opts.trials,
      maxenum: opts.maxenum,
      buildranks: opts.buildRanks ? 1 : 0,
      seed: opts.seed,
    }).toString();
  }

  /* ---------------------------------------------------------------- */
  /* equityQuiz                                                        */
  /* ---------------------------------------------------------------- */

  /* "42.5" -> 42.5; null unless it is a number in 0..100 */
  function parseGuess(text) {
    const s = String(text == null ? "" : text).trim();
    const v = parseFloat(s);
    return s === "" || isNaN(v) || v < 0 || v > 100 ? null : v;
  }

  function scoreGuess(stats, guess, equity) {
    const err = Math.abs(guess - equity);
    return { n: stats.n + 1, sum: stats.sum + err,
             best: Math.min(stats.best, err), worst: Math.max(stats.worst, err) };
  }

  const quizReveal = (s, truth) => ({
    ...s, status: "revealed", truth, error: null,
    stats: scoreGuess(s.stats, s.guess, truth.equity[0]),
  });

  /* `req` numbers the truth request: it changes on DEAL and RETRY, and
   * TRUTH / TRUTH_FAILED for any other number are late answers to an
   * earlier question and are dropped. */
  const equityQuiz = defineMachine({
    name: "equityQuiz",
    states: ["thinking", "waiting", "revealed", "failed"],
    initial: (question) => ({
      status: "thinking", qnum: 1, req: 1, question,
      guess: null, truth: null, error: null,
      stats: { n: 0, sum: 0, best: Infinity, worst: 0 },
    }),
    on: {
      "*": {
        DEAL: (s, e) => ({
          ...s, status: "thinking", qnum: s.qnum + 1, req: s.req + 1, question: e.question,
          guess: null, truth: null, error: null,
        }),
      },
      thinking: {
        TRUTH: (s, e) => (e.req !== s.req ? s : { ...s, truth: e.result }),
        TRUTH_FAILED: (s, e) => (e.req !== s.req ? s : { ...s, status: "failed", error: e.error }),
        SUBMIT: (s, e) => {
          if (typeof e.guess !== "number" || !(e.guess >= 0 && e.guess <= 100)) return s;
          const guessed = { ...s, guess: e.guess };
          return s.truth ? quizReveal(guessed, s.truth) : { ...guessed, status: "waiting" };
        },
      },
      waiting: {
        TRUTH: (s, e) => (e.req !== s.req ? s : quizReveal(s, e.result)),
        TRUTH_FAILED: (s, e) => (e.req !== s.req ? s : { ...s, status: "failed", error: e.error }),
      },
      revealed: {},
      failed: {
        /* ask for the truth again; a guess already given is kept */
        RETRY: (s) => ({ ...s, status: s.guess == null ? "thinking" : "waiting", req: s.req + 1, error: null }),
      },
    },
  });

  /* ---------------------------------------------------------------- */
  /* sprQuiz                                                           */
  /* ---------------------------------------------------------------- */

  /* is stacking off right for this dealt question? */
  const sprShouldShove = (q) => q.equity >= q.eqNeeded;

  const sprQuiz = defineMachine({
    name: "sprQuiz",
    states: ["dealing", "answering", "revealed", "failed"],
    initial: () => ({
      status: "dealing", qnum: 1, req: 1, q: null, choice: null, error: null,
      stats: { n: 0, right: 0, streak: 0, best: 0 },
    }),
    on: {
      "*": {
        DEAL: (s) => ({ ...s, status: "dealing", qnum: s.qnum + 1, req: s.req + 1,
                        q: null, choice: null, error: null }),
      },
      dealing: {
        DEALT: (s, e) => (e.req !== s.req ? s : { ...s, status: "answering", q: e.q }),
        DEAL_FAILED: (s, e) => (e.req !== s.req ? s : { ...s, status: "failed", error: e.error }),
      },
      answering: {
        ANSWER: (s, e) => {
          const ok = !!e.shove === sprShouldShove(s.q);
          const streak = ok ? s.stats.streak + 1 : 0;
          return {
            ...s, status: "revealed", choice: !!e.shove,
            stats: { n: s.stats.n + 1, right: s.stats.right + (ok ? 1 : 0),
                     streak, best: Math.max(s.stats.best, streak) },
          };
        },
      },
      revealed: {},
      failed: {},
    },
  });

  /* ---------------------------------------------------------------- */

  const MACHINES = { remote, cardEntry, equityQuiz, sprQuiz };

  /* the machines as data, for docs, tests and tooling */
  function describe() {
    const out = {};
    for (const [name, m] of Object.entries(MACHINES))
      out[name] = { states: [...m.states], transitions: m.transitions() };
    out.table = { events: [...TABLE_EVENTS], invariants: "tableInvariants(table)" };
    return out;
  }

  return {
    /* cards */
    RANKS, SUITS, HAND_SLOTS, BOARD_SLOTS, DEAD_SLOTS, MIN_PLAYERS, MAX_PLAYERS,
    idToStr, cardsToStr, strToIds, clampPct,
    /* machines */
    defineMachine, remote, remoteView, calcView,
    cardEntry, cardEntryKey,
    equityQuiz, parseGuess, scoreGuess,
    sprQuiz, sprShouldShove,
    describe,
    /* table */
    PLAYER_MODES, TABLE_EVENTS, newPlayer, tableInitial, tableReduce, tableInvariants,
    slotUsable, sameSlot, slotCard, usedCards, dealOrder, nextEmpty,
    /* derived */
    streetName, distributionFor, tableContext, chainStages, playerSpec,
    validateTable, equityQuery,
  };
});
