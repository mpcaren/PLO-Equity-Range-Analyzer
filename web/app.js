/* PLO5 Equity Lab — React UI (no build step: React UMD + htm) */
/* global React, ReactDOM, htm */
"use strict";

const html = htm.bind(React.createElement);
const { useState, useEffect, useRef, useMemo, useCallback, useReducer } = React;

/* State lives in machines.js (pure, unit-tested): every "in the middle
 * of something" in this file is a named state of one of those machines.
 * The components below only do I/O and rendering. */
const M = PLO5Machines;
const { RANKS, SUITS, idToStr, strToIds, remote, remoteView, calcView } = M;

/* ------------------------------------------------------------------ */
/* Card helpers (same encoding as the engine: id = rank*4 + suit)      */
/* ------------------------------------------------------------------ */

const SUITSYM = { c: "♣", d: "♦", h: "♥", s: "♠" };
const PCOLORS = ["#60a5fa", "#f87171", "#4ade80", "#fbbf24", "#c084fc", "#2dd4bf"];

const idRank = (id) => RANKS[id >> 2];
const idSuit = (id) => SUITS[id & 3];

/* fallback presets; /api/status serves per-machine calibrated ones
 * (written by plo5setup into plo5config.ini) */
const PRECISIONS = [
  { name: "Fast", trials: 200000, maxenum: 20000 },
  { name: "Balanced", trials: 1000000, maxenum: 200000 },
  { name: "Precise", trials: 10000000, maxenum: 2000000 },
];

const DEFAULT_CATEGORIES =
  ["High Card", "Pair", "Two Pair", "Trips", "Straight", "Flush", "Full House", "Quads", "Straight Flush"];

const fmtInt = (n) => Number(n).toLocaleString("en-US");

/* ------------------------------------------------------------------ */
/* Server access + small hooks                                         */
/* ------------------------------------------------------------------ */

const UNREACHABLE = "server unreachable — is plo5web.exe still running?";
const API_TIMEOUT_MS = 5 * 60 * 1000;   /* watchdog; real work finishes far sooner */

const apiError = (code, message) => Object.assign(new Error(message), { code });

/* GET a JSON endpoint. Resolves with the payload; rejects with an Error
 * carrying a machine-readable .code — the server's "code" field (e.g.
 * PLO5_ERR_RANKS), or NETWORK / UNAUTHORIZED / BAD_RESPONSE. */
async function api(path, params) {
  const qs = typeof params === "string" ? params : new URLSearchParams(params || {}).toString();
  const ctl = typeof AbortController === "function" ? new AbortController() : null;
  const timer = ctl ? setTimeout(() => ctl.abort(), API_TIMEOUT_MS) : null;
  let res, body = null;
  try {
    res = await fetch(qs ? path + "?" + qs : path, ctl ? { signal: ctl.signal } : undefined);
    const text = await res.text();
    try { body = JSON.parse(text); } catch { body = null; }
  } catch {
    throw apiError("NETWORK", UNREACHABLE);
  } finally {
    if (timer) clearTimeout(timer);
  }
  if (body && body.error) throw apiError(body.code || "ERROR", body.error);
  if (res.status === 401) throw apiError("UNAUTHORIZED", "password required — reload the page to sign in");
  if (!res.ok || body == null) throw apiError("BAD_RESPONSE", `unexpected answer from the server (HTTP ${res.status})`);
  return body;
}

const plainError = (e) => ({ code: (e && e.code) || "ERROR", message: (e && e.message) || "request failed" });

/* One `remote` machine plus the function that runs a request through
 * it: run(key, load). The machine drops answers that are not for the
 * latest key, so callers never track request ids themselves. */
function useRemote() {
  const [state, send] = useReducer(remote.reduce, undefined, remote.initial);
  const run = useCallback((key, load) => {
    send({ type: "REQUEST", key });
    return load().then(
      (data) => send({ type: "RESOLVE", key, data }),
      (e) => send({ type: "REJECT", key, error: plainError(e) }));
  }, []);
  return [state, run];
}

/* window keydown listener that always sees the latest handler */
function useWindowKey(handler, capture) {
  const ref = useRef(handler);
  ref.current = handler;
  useEffect(() => {
    const onKey = (ev) => ref.current(ev);
    window.addEventListener("keydown", onKey, !!capture);
    return () => window.removeEventListener("keydown", onKey, !!capture);
  }, [capture]);
}

/* A button the user reached with Tab keeps its own Enter/Space behaviour.
 * One that merely kept focus after a mouse click does not — there Enter
 * means what the page says it means (calculate / next hand).
 * (:focus-visible cannot tell these apart: browsers turn it on for a
 * mouse-focused button as soon as any key is pressed.) */
let focusMovedByKeyboard = false;
window.addEventListener("keydown", (ev) => { if (ev.key === "Tab") focusMovedByKeyboard = true; }, true);
window.addEventListener("pointerdown", () => { focusMovedByKeyboard = false; }, true);

function isKeyboardFocusedButton(el) {
  return focusMovedByKeyboard && !!el && el.tagName === "BUTTON";
}

/* transient message; a newer one replaces the older one's timer */
function useToast(ms) {
  const [toast, setToast] = useState(null);
  const timer = useRef(null);
  const show = useCallback((text) => {
    clearTimeout(timer.current);
    setToast(text);
    timer.current = setTimeout(() => setToast(null), ms);
  }, [ms]);
  useEffect(() => () => clearTimeout(timer.current), []);
  return [toast, show];
}

/* navigator.clipboard only exists on https/localhost; other devices
 * reach plo5web --lan over plain http, so fall back to execCommand */
async function copyText(text) {
  if (navigator.clipboard && window.isSecureContext) {
    try { await navigator.clipboard.writeText(text); return true; } catch { /* fall through */ }
  }
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.setAttribute("readonly", "");
  ta.style.cssText = "position:fixed;top:0;left:-9999px;opacity:0";
  document.body.appendChild(ta);
  ta.select();
  let ok = false;
  try { ok = document.execCommand("copy"); } catch { ok = false; }
  ta.remove();
  return ok;
}

/* ------------------------------------------------------------------ */
/* Small components                                                    */
/* ------------------------------------------------------------------ */

function CardFace({ id, used, onClick }) {
  return html`<div
    className=${"card s-" + idSuit(id) + (used ? " used" : "")}
    onClick=${onClick}
    title=${idToStr(id)}
  >${idRank(id)}${SUITSYM[idSuit(id)]}</div>`;
}

/* name = "p0:2" / "b:0" / "b2:4" / "d:7" (data-slot, for tests and tools);
 * pending = rank typed on the keyboard that is still waiting for its suit */
function Slot({ card, active, onClick, name, pending }) {
  if (card != null)
    return html`<div className=${"slot filled card s-" + idSuit(card) + (active ? " active" : "")}
      data-slot=${name} data-card=${idToStr(card)}
      onClick=${onClick}>${idRank(card)}${SUITSYM[idSuit(card)]}</div>`;
  return html`<div className=${"slot" + (active ? " active" : "")} data-slot=${name} onClick=${onClick}>
    ${active && pending != null && html`<span className="pend" title="now type the suit: c d h s">${RANKS[pending]}?</span>`}
  </div>`;
}

function HandText({ str }) {
  const ids = strToIds(str) || [];
  return html`<span className="handtext">
    ${ids.map((id, i) => html`<span key=${i} className=${"s-" + idSuit(id)}>${idRank(id)}${SUITSYM[idSuit(id)]}</span>`)}
  </span>`;
}

function Deck({ usedSet, onPick }) {
  const rows = [3, 2, 1, 0]; /* spades, hearts, diamonds, clubs */
  const cells = [];
  for (const s of rows)
    for (let col = 0; col < 13; col++) {
      const id = (12 - col) * 4 + s;
      cells.push(html`<${CardFace} key=${id} id=${id} used=${usedSet.has(id)}
        onClick=${() => onPick(id)} />`);
    }
  return html`<div className="deck">${cells}</div>`;
}

function RangeSlider({ lo, hi, color, onChange }) {
  const ref = useRef(null);
  const drag = useRef(null);
  const pctOf = (ev) => {
    const r = ref.current.getBoundingClientRect();
    return Math.max(0, Math.min(100, Math.round(((ev.clientX - r.left) / r.width) * 100)));
  };
  const onDown = (ev) => {
    const p = pctOf(ev);
    drag.current = Math.abs(p - lo) <= Math.abs(p - hi) ? "lo" : "hi";
    ev.currentTarget.setPointerCapture(ev.pointerId);
    apply(p);
  };
  const apply = (p) => {
    if (drag.current === "lo") onChange(Math.min(p, hi), hi);
    else onChange(lo, Math.max(p, lo));
  };
  const onMove = (ev) => { if (drag.current) apply(pctOf(ev)); };
  /* the drag ends however the pointer goes away, not just on a clean release */
  const onUp = () => { drag.current = null; };
  return html`<div className="rslider" ref=${ref} style=${{ color }}
    onPointerDown=${onDown} onPointerMove=${onMove} onPointerUp=${onUp}
    onPointerCancel=${onUp} onLostPointerCapture=${onUp}>
    <div className="track" />
    <div className="band" style=${{ left: lo + "%", width: hi - lo + "%", background: color }} />
    <div className="thumb" style=${{ left: lo + "%" }} />
    <div className="thumb" style=${{ left: hi + "%" }} />
  </div>`;
}

function HTMini({ dist, cats, onClick }) {
  if (!dist) return null;
  return html`<div className="htbar" title="Hand type distribution — click for details" onClick=${onClick}>
    ${dist.map((v, i) =>
      v >= 0.25
        ? html`<div key=${i} className=${"cat" + i} style=${{ width: v + "%" }}
            title=${cats[i] + " " + v.toFixed(1) + "%"} />`
        : null)}
  </div>`;
}

function HTBig({ dist, cats }) {
  return html`<div className="htbig">
    ${dist.map((v, i) =>
      v >= 0.15
        ? html`<div key=${i} className=${"cat" + i} style=${{ width: v + "%" }}
            title=${cats[i] + " " + v.toFixed(1) + "%"} />`
        : null)}
  </div>`;
}

/* `result.input` is the table the numbers were computed for, so the
 * labels always match the bars even after the table has moved on */
function HandTypesModal({ result, outdated, cats, onClose }) {
  useWindowKey((ev) => { if (ev.key === "Escape") onClose(); });
  const playerLabels = result.input.specs;
  const boards = result.double ? [["Board A", result.handType], ["Board B", result.handTypeB]]
                               : [[null, result.handType]];
  return html`<div className="overlay" onClick=${(e) => { if (e.target === e.currentTarget) onClose(); }}>
    <div className="modal" data-overlay="handTypes">
      <button className="btn small ghost close" onClick=${onClose}>Close</button>
      <h3>Hand Type Distribution</h3>
      ${outdated && html`<div className="hint" role="status">
        The table has changed since this was calculated — these are the previous results.</div>`}
      <div className="legend">
        ${cats.map((c, i) => html`<span key=${i}><i className=${"cat" + i} /> ${c}</span>`)}
      </div>
      ${boards.map(([bname, ht], bi) => html`<div key=${bi}>
        ${bname && html`<h2 style=${{ marginTop: 14 }}>${bname}</h2>`}
        ${ht.map((dist, p) => html`<div key=${p}>
          <div style=${{ fontWeight: 650, fontSize: 13, marginTop: 10 }} className=${"p" + p}>
            Player ${p + 1} ${playerLabels[p] ? " — " + playerLabels[p] : ""}
          </div>
          <${HTBig} dist=${dist} cats=${cats} />
        </div>`)}
        <table className="httable">
          <thead><tr><th>Player</th>${cats.map((c, i) => html`<th key=${i}>${c}</th>`)}</tr></thead>
          <tbody>
            ${ht.map((dist, p) => html`<tr key=${p}>
              <td className=${"p" + p}>P${p + 1}</td>
              ${dist.map((v, i) => html`<td key=${i}>${v < 0.005 ? "—" : v.toFixed(2) + "%"}</td>`)}
            </tr>`)}
          </tbody>
        </table>
      </div>`)}
    </div>
  </div>`;
}

/* ------------------------------------------------------------------ */
/* Equity quiz (port of the desktop plo5quiz trainer)                  */
/* ------------------------------------------------------------------ */

function dealQuiz(noppSel, dbl) {
  const deck = [...Array(52).keys()];
  for (let i = 0; i < 11; i++) {
    const j = i + Math.floor(Math.random() * (52 - i));
    [deck[i], deck[j]] = [deck[j], deck[i]];
  }
  return {
    hero: deck.slice(0, 5).sort((a, b) => b - a),
    flop: deck.slice(5, 8),
    flop2: deck.slice(8, 11),
    nopp: noppSel || 1 + Math.floor(Math.random() * 5),
    dbl,
  };
}

function gradeOf(err) {
  if (err <= 1.5) return ["perfect", "qgood"];
  if (err <= 3) return ["excellent", "qgood"];
  if (err <= 6) return ["good", "qmid"];
  if (err <= 10) return ["rough", "qmid"];
  return ["way off", "qbad"];
}

function QCards({ ids }) {
  return html`<div className="qcards">
    ${ids.map((id, i) => html`<div key=${i} className=${"card static s-" + idSuit(id)}>
      ${idRank(id)}${SUITSYM[idSuit(id)]}</div>`)}
  </div>`;
}

function EquityQuiz() {
  const [dbl, setDbl] = useState(false);
  const [noppSel, setNoppSel] = useState(0); /* 0 = random, 1..5 fixed */
  /* thinking -> (waiting ->) revealed | failed: see equityQuiz in machines.js */
  const [quiz, send] = useReducer(M.equityQuiz.reduce, undefined,
    () => M.equityQuiz.initial(dealQuiz(0, false)));
  const [guess, setGuess] = useState("");
  const [hint, setHint] = useState(null);
  const inputRef = useRef(null);
  const q = quiz.question;
  const thinking = quiz.status === "thinking";

  const deal = (sel, d) => {
    send({ type: "DEAL", question: dealQuiz(sel, d) });
    setGuess("");
    setHint(null);
  };

  useEffect(() => { inputRef.current && inputRef.current.focus(); }, [quiz.qnum]);

  /* compute the truth in the background while the user thinks; `req`
   * changes with every new question and every retry */
  useEffect(() => {
    const req = quiz.req;
    api("/api/equity", {
      players: [M.cardsToStr(q.hero), ...Array(q.nopp).fill("random")].join(","),
      board: M.cardsToStr(q.flop),
      board2: q.dbl ? M.cardsToStr(q.flop2) : "",
      double: q.dbl ? 1 : 0,
      trials: 500000,
      maxenum: 0,
      buildranks: 1,
    }).then(
      (result) => send({ type: "TRUTH", req, result }),
      (e) => send({ type: "TRUTH_FAILED", req, error: plainError(e) }));
    // eslint-disable-next-line
  }, [quiz.req]);

  const submit = () => {
    const v = M.parseGuess(guess);
    if (v == null) {
      setHint("Enter your equity estimate as 0–100");
      return;
    }
    setHint(null);
    send({ type: "SUBMIT", guess: v });
  };

  const doEnter = () => { if (thinking) submit(); else deal(noppSel, dbl); };

  useWindowKey((ev) => {
    if (ev.key !== "Enter" || isKeyboardFocusedButton(ev.target)) return;
    ev.preventDefault();      /* a mouse-focused button must not fire as well */
    ev.stopPropagation();
    doEnter();
  }, true);

  const res = quiz.truth;
  const gval = quiz.guess;
  const eq = res ? res.equity[0] : null;
  const err = quiz.status === "revealed" ? Math.abs(gval - eq) : null;
  const [gtxt, gcls] = err != null ? gradeOf(err) : ["", ""];
  const winLbl = q.dbl ? "scoop" : "win";
  const stats = quiz.stats;

  return html`<div data-quiz="equity" data-state=${quiz.status}>
      <h3>Equity estimate — Question ${quiz.qnum}</h3>
      <div className="qstats">
        ${stats.n > 0
          ? `answered ${stats.n} · avg error ${(stats.sum / stats.n).toFixed(1)}pp · best ${stats.best.toFixed(1)} · worst ${stats.worst.toFixed(1)}`
          : "estimate your equity, press Enter"}
      </div>

      <div className="qsettings">
        <div className="seg mini">
          <button className=${!dbl ? "on" : ""} onClick=${() => { setDbl(false); deal(noppSel, false); }}>Single board</button>
          <button className=${dbl ? "on" : ""} onClick=${() => { setDbl(true); deal(noppSel, true); }}>Double board · split</button>
        </div>
        <span className="qopplbl">Opponents</span>
        <div className="seg mini">
          ${[0, 1, 2, 3, 4, 5].map((i) => html`<button key=${i}
            className=${noppSel === i ? "on" : ""}
            onClick=${() => { setNoppSel(i); deal(i, dbl); }}>${i === 0 ? "Rnd" : i}</button>`)}
        </div>
      </div>

      <div className="qlbl">Your hand</div>
      <${QCards} ids=${q.hero} />

      <div className="qlbl">
        ${q.dbl
          ? `Flop A — vs ${q.nopp} random opponent${q.nopp === 1 ? "" : "s"} · each board pays half`
          : `Flop — vs ${q.nopp} random opponent${q.nopp === 1 ? "" : "s"} (full range)`}
      </div>
      <${QCards} ids=${q.flop} />
      ${q.dbl && html`
        <div className="qlbl">Flop B</div>
        <${QCards} ids=${q.flop2} />`}

      <div className="qinput">
        <span>Your equity estimate (%):</span>
        <input ref=${inputRef} type="number" min="0" max="100" step="0.1"
          inputMode="decimal" enterKeyHint="go"
          value=${guess} disabled=${!thinking}
          onChange=${(e) => setGuess(e.target.value)} />
        <button className=${"btn" + (thinking ? " primary" : "")} onClick=${doEnter}>
          ${thinking ? "Submit" : "Next hand"}
        </button>
      </div>
      ${hint && html`<div className="qhint" role="status">${hint}</div>`}

      ${quiz.status === "waiting" && html`<div className="qreveal">
        <div className="qcomputing"><span className="spin" />computing…</div>
      </div>`}

      ${quiz.status === "failed" && html`<div className="qreveal">
        <div className="errbox" role="alert">Could not compute the answer — ${quiz.error.message}</div>
        <button className="btn" style=${{ marginTop: 12 }} onClick=${() => send({ type: "RETRY" })}>Try again</button>
      </div>`}

      ${quiz.status === "revealed" && html`<div className="qreveal">
          <div className="qbar">
            <div className="qfill" style=${{ width: Math.max(0, Math.min(100, eq)) + "%" }} />
            <div className=${"qmark " + gcls} style=${{ left: Math.max(0, Math.min(100, gval)) + "%" }} />
          </div>
          <div className="qbig">Equity ${eq.toFixed(1)}%</div>
          <div className=${"qgrade " + gcls}>you said ${gval.toFixed(1)} — error ${err.toFixed(1)}pp (${gtxt})</div>
          <div className="qsub">
            ${winLbl} ${res.win[0].toFixed(1)}% · tie ${res.tie[0].toFixed(1)}%${res.pct && res.pct[0] != null
              ? ` · your hand is the ${res.pct[0].toFixed(0)}th percentile ${q.dbl ? "across both flops" : "on this flop"}`
              : ""}
          </div>
      </div>`}

      <div className="qfoot"><span className="kbd">Enter</span> = submit / next question · <span className="kbd">Esc</span> closes</div>
  </div>`;
}

/* ------------------------------------------------------------------ */
/* Stack-off quiz: shove or fold at the dealt SPR? Hands are dealt a   */
/* chosen distance (in equity pp) from the stack-off threshold.        */
/* ------------------------------------------------------------------ */

function SprQuiz() {
  const [sprSel, setSprSel] = useState(0);   /* 0 = random 3-10 */
  const [noppSel, setNoppSel] = useState(0); /* 0 = random 1-5 */
  const [margin, setMargin] = useState(5);   /* pp from the stack-off point */
  /* dealing -> answering -> revealed | failed: see sprQuiz in machines.js */
  const [quiz, send] = useReducer(M.sprQuiz.reduce, undefined, M.sprQuiz.initial);
  const q = quiz.q;

  /* every DEAL bumps `req`; the settings in effect at that moment apply */
  useEffect(() => {
    const req = quiz.req;
    const spr = sprSel || Math.round((3 + Math.random() * 7) * 2) / 2;
    const nopp = noppSel || 1 + Math.floor(Math.random() * 5);
    const off = (Math.random() < 0.5 ? 1 : -1) * margin;
    api("/api/random", { street: 3, count: 1 })
      .then((rf) => api("/api/sprquiz", { board: rf.board, spr, opp: nopp, offset: off, pot: 10 }))
      .then(
        (dealt) => send({ type: "DEALT", req, q: dealt }),
        (e) => send({ type: "DEAL_FAILED", req, error: plainError(e) }));
    // eslint-disable-next-line
  }, [quiz.req]);

  const deal = () => send({ type: "DEAL" });
  const answer = (shove) => send({ type: "ANSWER", shove });

  useWindowKey((ev) => {
    if (ev.target.tagName === "INPUT" || ev.ctrlKey || ev.metaKey || ev.altKey) return;
    const k = ev.key.toLowerCase();
    if (quiz.status === "answering" && (k === "s" || k === "f")) {
      answer(k === "s");
    } else if ((quiz.status === "revealed" || quiz.status === "failed") &&
               (ev.key === "Enter" || k === " ") && !isKeyboardFocusedButton(ev.target)) {
      ev.preventDefault();    /* a mouse-focused button must not fire as well */
      deal();
    }
  }, true);

  const heroIds = q ? strToIds(q.hand) : null;
  const flopIds = q ? strToIds(q.board) : null;
  const good = q ? M.sprShouldShove(q) : false;
  const correct = quiz.status === "revealed" && quiz.choice === good;
  const stats = quiz.stats;

  return html`<div data-quiz="spr" data-state=${quiz.status}>
    <h3>Stack-off quiz — Question ${quiz.qnum}</h3>
    <div className="qstats">
      ${stats.n > 0
        ? `answered ${stats.n} · correct ${stats.right} (${(100 * stats.right / stats.n).toFixed(0)}%) · streak ${stats.streak} · best ${stats.best}`
        : "flop stack-off: shove or fold? press S / F"}
    </div>

    <div className="qsettings">
      <span className="qseglbl">SPR</span>
      <div className="seg mini">
        ${[0, 3, 5, 7, 10].map((v) => html`<button key=${v}
          className=${sprSel === v ? "on" : ""}
          onClick=${() => { setSprSel(v); deal(); }}>${v === 0 ? "Rnd" : v}</button>`)}
      </div>
      <span className="qseglbl">Opponents</span>
      <div className="seg mini">
        ${[0, 1, 2, 3, 4, 5].map((i) => html`<button key=${i}
          className=${noppSel === i ? "on" : ""}
          onClick=${() => { setNoppSel(i); deal(); }}>${i === 0 ? "Rnd" : i}</button>`)}
      </div>
      <label className="qmargin">
        hands dealt
        <input type="number" min="1" max="20" step="0.5" value=${margin}
          inputMode="decimal"
          onChange=${(e) => setMargin(Math.max(1, Math.min(20, +e.target.value || 1)))} />
        pp from the stack-off point
        <span className="qdim">(smaller = harder · applies from the next hand)</span>
      </label>
    </div>

    ${quiz.status === "failed" && html`<div style=${{ textAlign: "left" }}>
      <div className="errbox" role="alert">${quiz.error.message}</div>
      <button className="btn primary" style=${{ marginTop: 12 }} onClick=${deal}>Try again · Enter</button>
    </div>`}
    ${quiz.status === "dealing" && html`<div className="qcomputing" style=${{ margin: "44px 0" }}>
      <span className="spin" />dealing a hand near the stack-off point…</div>`}

    ${q && html`
      <div className="qlbl">Flop · SPR ${q.spr} · pot ${q.pot.toFixed(0)} · stacks ${q.stack.toFixed(0)}</div>
      <${QCards} ids=${flopIds} />
      <div className="qlbl">
        Your hand — ${q.opp} villain${q.opp === 1 ? "" : "s"} stack${q.opp === 1 ? "s" : ""} off
        the top ${q.mdf.toFixed(0)}% of hands${q.bandWidened ? "*" : ""}
      </div>
      <${QCards} ids=${heroIds} />

      ${quiz.status === "answering" && html`<div className="qanswers">
        <button className="btn primary" onClick=${() => answer(true)}>Stack off · S</button>
        <button className="btn" onClick=${() => answer(false)}>Fold · F</button>
      </div>`}

      ${quiz.status === "revealed" && html`<div className="qreveal">
        <div className=${"qbig " + (correct ? "qgood" : "qbad")}>
          ${correct ? "Correct" : "Wrong"} — ${good ? "stack off" : "fold"}
        </div>
        <div className="qbar">
          <div className="qfill" style=${{ width: Math.min(100, q.equity) + "%" }} />
          <div className=${"qmark " + (good ? "qgood" : "qbad")}
            style=${{ left: Math.min(100, q.eqNeeded) + "%" }} />
        </div>
        <div className="qgrade">
          your equity ${q.equity.toFixed(1)}% vs ${q.eqNeeded.toFixed(1)}% needed —
          ${good ? "+" : "−"}${Math.abs(q.equity - q.eqNeeded).toFixed(1)}pp
          ${good ? "above" : "below"} the stack-off point
        </div>
        <div className="qsub">
          villain range: top ${q.mdf.toFixed(1)}% (band ${q.bandLo.toFixed(0)}–${q.bandHi.toFixed(0)}
          ${q.bandWidened ? ", widened to stay dealable" : ""})
          ${!good && q.breakevenFold != null
            ? ` · a shove still breaks even with ${q.breakevenFold.toFixed(0)}% folds`
            : ""}
        </div>
        <button className="btn primary" style=${{ marginTop: 14 }}
          onClick=${deal}>Next hand · Enter</button>
      </div>`}
    `}
  </div>`;
}

function QuizModal({ onClose }) {
  const [mode, setMode] = useState("eq");
  useWindowKey((ev) => { if (ev.key === "Escape") onClose(); });
  return html`<div className="overlay" onClick=${(e) => { if (e.target === e.currentTarget) onClose(); }}>
    <div className="modal quiz" data-overlay="quiz">
      <button className="btn small ghost close" onClick=${onClose}>Close</button>
      <div className="qmodebar">
        <div className="seg mini">
          <button className=${mode === "eq" ? "on" : ""} onClick=${() => setMode("eq")}>Equity estimate</button>
          <button className=${mode === "spr" ? "on" : ""} onClick=${() => setMode("spr")}>Stack-off</button>
        </div>
      </div>
      ${mode === "eq" ? html`<${EquityQuiz} />` : html`<${SprQuiz} />`}
    </div>
  </div>`;
}

/* ------------------------------------------------------------------ */
/* Main app                                                            */
/* ------------------------------------------------------------------ */

/* which street filters are set but cannot narrow on the current board */
function chainNote(stages) {
  const idle = stages.filter((st) => st.set && !st.effective).map((st) => st.street);
  if (idle.length === 0) return null;
  if (idle.length === 2) return "flop + turn filters are not in effect on this board — each narrows from the next street on";
  return idle[0] === "flop"
    ? "flop filter is not in effect on this board — it narrows from the turn on"
    : "turn filter is not in effect on this board — it narrows on the river";
}

function App() {
  /* players, boards, dead cards, cursor: one reducer, one consistent step
   * per user action (tableReduce / tableInvariants in machines.js) */
  const [table, dispatch] = useReducer(M.tableReduce, undefined, M.tableInitial);
  const [prec, setPrec] = useState(1);
  const [auto, setAuto] = useState(false);
  const [buildRanks, setBuildRanks] = useState(true);
  const [overlay, setOverlay] = useState(null);         /* null | "handTypes" | "quiz" */
  const [entry, setEntry] = useState(M.cardEntry.initial); /* keyboard: rank waiting for a suit */
  const [toast, showToast] = useToast(1800);

  /* request/response slots — each one is a `remote` machine */
  const [status, runStatus] = useRemote();   /* engine status */
  const [calc, runCalc] = useRemote();       /* equity calculation */
  const [lookup, runLookup] = useRemote();   /* pct -> hand */
  const [finder, runFinder] = useRemote();   /* equity -> hand */

  const [pctQ, setPctQ] = useState(30);
  const [eqQ, setEqQ] = useState(55);

  const { players, board, board2, dead, dbl, active, selP } = table;

  const loadStatus = useCallback(() => runStatus("status", () => api("/api/status")), [runStatus]);
  useEffect(() => { loadStatus(); }, [loadStatus]);

  /* until the engine has answered, "is the rank table there?" is unknown
   * (null), which is not the same as missing */
  const info = status.data;
  const ranks = info ? !!info.ranks : null;
  const cats = info && info.categories && info.categories.length ? info.categories : DEFAULT_CATEGORIES;
  const precs = info && info.presets && info.presets.length === 3 ? info.presets : PRECISIONS;

  /* ---- derived table facts ---- */
  const usedSet = useMemo(() => M.usedCards(table), [table]);
  const ctx = useMemo(() => M.tableContext(table), [table]);
  const blocked = useMemo(() => M.validateTable(table, { ranks }), [table, ranks]);

  const query = useMemo(() => (blocked ? null : M.equityQuery(table, {
    trials: precs[prec].trials,
    maxenum: precs[prec].maxenum,
    buildRanks,
    seed: 3141592,
  })), [table, blocked, precs, prec, buildRanks]);

  /* loading | blocked | failed | fresh | stale | empty, plus what to show */
  const view = calcView(calc, query);
  const result = view.result;

  /* ---- calculate ---- */
  const calculate = () => {
    if (!query) return;
    if (calc.status === "loading" && calc.key === query) return;   /* already on its way */
    /* remember what the numbers were computed for: labels in Copy and in
     * the hand-types window must not follow later edits of the table */
    const input = {
      specs: players.map((p) => M.playerSpec(p, dbl)),
      boardStr: ctx.boardStr, board2Str: ctx.board2Str, dbl,
    };
    runCalc(query, () => api("/api/equity", query).then((j) => ({ ...j, input })));
  };
  const calcRef = useRef(calculate);
  calcRef.current = calculate;

  /* auto mode: debounced, and one request at a time — the engine works
   * through requests in order, so sending the next one early only makes
   * it compute answers nobody is waiting for */
  useEffect(() => {
    if (!auto || !query || calc.status === "loading") return;
    if (calc.dataKey === query) return;                              /* already shown */
    if (calc.status === "failed" && calc.key === query) return;      /* failed: wait for a change */
    const t = setTimeout(() => calcRef.current(), 350);
    return () => clearTimeout(t);
  }, [auto, query, calc.status, calc.key, calc.dataKey]);

  /* ---- keyboard entry ---- */
  useWindowKey((ev) => {
    if (overlay) return;
    const tag = ev.target && ev.target.tagName;
    if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") return;
    if (ev.key === "Enter") {
      if (isKeyboardFocusedButton(ev.target)) return;
      ev.preventDefault();    /* a mouse-focused button must not fire as well */
      calculate();
      return;
    }
    if (ev.key === "Delete" || ev.key === "Backspace") {
      dispatch({ type: "CLEAR_ACTIVE" });
      return;
    }
    const step = M.cardEntryKey(entry, ev.key, { ctrl: ev.ctrlKey, meta: ev.metaKey, alt: ev.altKey });
    if (step.state !== entry) setEntry(step.state);
    if (step.card != null) dispatch({ type: "PLACE_CARD", id: step.card });
  });

  /* ---- tools ---- */
  const lookupKey = useMemo(() => new URLSearchParams({
    pct: pctQ,
    board: ctx.nb >= 3 ? ctx.boardStr : "",
    board2: dbl && ctx.nb2 >= 3 ? ctx.board2Str : "",
  }).toString(), [pctQ, ctx, dbl]);

  useEffect(() => {
    const t = setTimeout(() => runLookup(lookupKey, () => api("/api/lookup", lookupKey)), 350);
    return () => clearTimeout(t);
  }, [lookupKey, runLookup]);
  const lookupView = remoteView(lookup, lookupKey);   /* fresh = hand is for the current board */

  /* a found hand belongs to the board it was searched on */
  const finderCtx = `${ctx.boardStr}|${ctx.board2Str}|${dbl ? 1 : 0}`;
  const finderBusy = finder.status === "loading";
  const finderFresh = !!finder.data && finder.data.ctxKey === finderCtx;
  const findEq = () => {
    if (finderBusy) return;
    const ctxKey = finderCtx;
    runFinder(`${ctxKey}|${eqQ}`, () => api("/api/findeq", {
      target: eqQ, board: ctx.boardStr, board2: ctx.board2Str, double: dbl ? 1 : 0,
    }).then((j) => ({ ...j, ctxKey })));
  };

  const randomBoard = async (street) => {
    const held = [...M.usedCards({ ...table, board: [], board2: [] })];
    try {
      const j = await api("/api/random", { street, count: dbl ? 2 : 1, used: held.map(idToStr).join("") });
      /* dropped by the reducer if the table changed under the request */
      dispatch({ type: "SET_BOARDS", dbl, board: strToIds(j.board) || [], board2: strToIds(j.board2) || [] });
    } catch (e) {
      showToast(e.message);
    }
  };

  const dealTo = (handStr, pi) => dispatch({ type: "DEAL_HAND", p: pi, ids: strToIds(handStr) });

  const copyResults = async () => {
    if (!result) return;
    const inp = result.input;
    const lines = inp.specs.map((spec, i) =>
      `P${i + 1} ${spec.padEnd(16)} equity ${result.equity[i].toFixed(2)}%` +
      `  win ${result.win[i].toFixed(2)}%  tie ${result.tie[i].toFixed(2)}%`);
    if (inp.boardStr) lines.push(`board ${inp.boardStr}`);
    if (inp.dbl && inp.board2Str) lines.push(`board B ${inp.board2Str}`);
    lines.push(result.exact ? `(exact, ${fmtInt(result.samples)} runouts)`
                            : `(Monte Carlo, ${fmtInt(result.samples)} trials)`);
    showToast((await copyText(lines.join("\n"))) ? "Copied to clipboard" : "Could not copy — clipboard unavailable");
  };

  /* ---- mutators ---- */
  const setPlayerCount = (n) => dispatch({ type: "SET_PLAYER_COUNT", n });
  const setMode = (p, mode) => dispatch({ type: "SET_MODE", p, mode });
  const patchPlayer = (p, patch) => dispatch({ type: "PATCH_PLAYER", p, patch });
  const setActive = (slot) => dispatch({ type: "SET_ACTIVE", slot });
  const isActive = (zone, i, p) => M.sameSlot(active, { zone, i, p });
  const pendingRank = entry.status === "awaitingSuit" ? entry.rank : null;

  /* state snapshot for the console, tests and tools: PLO5.getState() */
  useEffect(() => {
    window.PLO5 = {
      machines: M,
      getState: () => ({
        table, context: ctx, blocked, query,
        calc: { ...calc, phase: view.phase, outdated: view.outdated },
        status, lookup, finder, overlay, cardEntry: entry, auto, precision: precs[prec],
      }),
    };
  });

  /* ------------------------------------------------------------------ */

  return html`<div className="app" data-calc=${view.phase} data-blocked=${blocked ? blocked.code : null}
      data-dist=${ctx.dist || "none"} data-double=${dbl ? "1" : "0"} data-overlay=${overlay}>
    <div className="topbar">
      <div className="brand">
        <img src="/logo.svg" alt="" />
        <div>
          <h1>PLO5 Equity Lab</h1>
          <span className="sub">5-card Omaha · range analyzer</span>
        </div>
      </div>
      <div className="seg">
        <button className=${!dbl ? "on" : ""} onClick=${() => dispatch({ type: "SET_DOUBLE", on: false })}>Single board</button>
        <button className=${dbl ? "on" : ""} onClick=${() => dispatch({ type: "SET_DOUBLE", on: true })}>Double board · split</button>
      </div>
      <select value=${prec} onChange=${(e) => setPrec(+e.target.value)}>
        ${precs.map((p, i) => html`<option key=${i} value=${i}>${p.name} — ${fmtInt(p.trials)} trials</option>`)}
      </select>
      <label className="check">
        <input type="checkbox" checked=${auto} onChange=${(e) => setAuto(e.target.checked)} /> Auto
      </label>
      <button className="btn" onClick=${() => setOverlay("quiz")}>Quiz</button>
      <button className="btn primary" disabled=${!!blocked} onClick=${calculate}>
        ${view.phase === "loading" && html`<span className="spin" />`}Calculate
      </button>
    </div>

    <div className="grid">
      <div>
        <div className="panel">
          <h2>Board
            <span className="spacer" />
            <span style=${{ color: "var(--text-dim)", fontWeight: 500, textTransform: "none", letterSpacing: 0 }}>random:</span>
            <button className="btn small ghost" onClick=${() => randomBoard(3)}>Flop</button>
            <button className="btn small ghost" onClick=${() => randomBoard(4)}>Turn</button>
            <button className="btn small ghost" onClick=${() => randomBoard(5)}>River</button>
          </h2>
          <div className="boardrow">
            <div className="boardgroup">
              <div className="lbl">${dbl ? "Board A" : "Board"}</div>
              <div className="cardrow">
                ${board.map((c, i) => html`<${Slot} key=${i} card=${c} name=${"b:" + i}
                  active=${isActive("b", i)} pending=${pendingRank}
                  onClick=${() => setActive({ zone: "b", i })} />`)}
              </div>
            </div>
            ${dbl && html`<div className="boardgroup">
              <div className="lbl">Board B</div>
              <div className="cardrow">
                ${board2.map((c, i) => html`<${Slot} key=${i} card=${c} name=${"b2:" + i}
                  active=${isActive("b2", i)} pending=${pendingRank}
                  onClick=${() => setActive({ zone: "b2", i })} />`)}
              </div>
            </div>`}
            <div className="boardgroup">
              <div className="lbl">Dead</div>
              <div className="cardrow">
                ${dead.map((c, i) => html`<${Slot} key=${i} card=${c} name=${"d:" + i}
                  active=${isActive("d", i)} pending=${pendingRank}
                  onClick=${() => setActive({ zone: "d", i })} />`)}
              </div>
            </div>
          </div>
        </div>

        <div className="panel">
          <h2>Players
            <span className="seg mini" style=${{ marginLeft: 4 }}>
              <button onClick=${() => setPlayerCount(players.length - 1)}>−</button>
              <button className="on">${players.length}</button>
              <button onClick=${() => setPlayerCount(players.length + 1)}>+</button>
            </span>
            <span className="spacer" />
            ${result && html`<span style=${{ color: "var(--text-dim)", fontWeight: 500, textTransform: "none", letterSpacing: 0 }}>
              ${result.exact ? `Exact — ${fmtInt(result.samples)} runouts` : `Monte Carlo — ${fmtInt(result.samples)} trials`} · ${result.ms.toFixed(0)} ms
            </span>`}
            <button className="btn small ghost" onClick=${copyResults} disabled=${!result}>Copy</button>
            <button className="btn small ghost" onClick=${() => setOverlay("handTypes")} disabled=${!result}>Hand types</button>
            <button className="btn small ghost" onClick=${() => dispatch({ type: "CLEAR_ALL" })}>Clear all</button>
          </h2>

          ${players.map((p, pi) => {
            const color = PCOLORS[pi];
            const res = result && pi < result.equity.length ? result : null;
            const stages = p.mode === "range" && !dbl ? M.chainStages(p, ctx) : null;
            const note = stages && chainNote(stages);
            return html`<div className="player" key=${pi} data-player=${pi} data-mode=${p.mode}>
              <div className=${"pname p" + pi}>P${pi + 1}</div>
              <div className="seg mini" style=${{ alignSelf: "start", marginTop: 14 }}>
                <button className=${p.mode === "hand" ? "on" : ""} onClick=${() => setMode(pi, "hand")}>Hand</button>
                <button className=${p.mode === "range" ? "on" : ""} onClick=${() => setMode(pi, "range")}>Range</button>
                <button className=${p.mode === "random" ? "on" : ""} onClick=${() => setMode(pi, "random")}>Rnd</button>
              </div>

              <div className="pcontent">
                ${p.mode === "hand" && html`<div className="cardrow">
                  ${p.cards.map((c, i) => html`<${Slot} key=${i} card=${c} name=${"p" + pi + ":" + i}
                    active=${isActive("p", i, pi)} pending=${pendingRank}
                    onClick=${() => setActive({ zone: "p", p: pi, i })} />`)}
                  ${res && !view.outdated && res.pct && res.pct[pi] != null &&
                    html`<span className="chip">pct ${res.pct[pi].toFixed(1)}</span>`}
                </div>`}
                ${p.mode === "range" && html`<div>
                  <div className="rangebar">
                    <input type="number" min="0" max="100" value=${p.lo}
                      onChange=${(e) => patchPlayer(pi, { lo: e.target.value })} />
                    <span style=${{ color: "var(--text-dim)" }}>–</span>
                    <input type="number" min="0" max="100" value=${p.hi}
                      onChange=${(e) => patchPlayer(pi, { hi: e.target.value })} />
                    <span style=${{ color: "var(--text-dim)", fontSize: 12 }}>pctile</span>
                  </div>
                  <${RangeSlider} lo=${p.lo} hi=${p.hi} color=${color}
                    onChange=${(lo, hi) => patchPlayer(pi, { lo, hi })} />
                  ${stages && html`<div className="chainrow">
                    <span className=${"tag" + (note ? " idle" : "")}>${stages.some((st) => st.set) ? "chained" : "filters"}</span>
                    flop
                    <input type="number" min="0" max="100" value=${p.chain[0].lo} onChange=${(e) =>
                      patchPlayer(pi, { chain: [{ ...p.chain[0], lo: e.target.value }, p.chain[1]] })} />
                    –
                    <input type="number" min="0" max="100" value=${p.chain[0].hi} onChange=${(e) =>
                      patchPlayer(pi, { chain: [{ ...p.chain[0], hi: e.target.value }, p.chain[1]] })} />
                    turn
                    <input type="number" min="0" max="100" value=${p.chain[1].lo} onChange=${(e) =>
                      patchPlayer(pi, { chain: [p.chain[0], { ...p.chain[1], lo: e.target.value }] })} />
                    –
                    <input type="number" min="0" max="100" value=${p.chain[1].hi} onChange=${(e) =>
                      patchPlayer(pi, { chain: [p.chain[0], { ...p.chain[1], hi: e.target.value }] })} />
                  </div>`}
                  ${note && html`<div className="chainnote">${note}</div>`}
                </div>`}
                ${p.mode === "random" && html`<div className="random-note">random hand every trial</div>`}
              </div>

              <button className="xbtn" title="Clear player" onClick=${() => dispatch({ type: "CLEAR_PLAYER", p: pi })}>×</button>

              <div className=${"result" + (view.outdated ? " stale" : "")}>
                ${res && html`
                  <div className="eqline">
                    <div className="eqbar"><div className="fill" style=${{ width: res.equity[pi] + "%", color }} /></div>
                    <div className="eqpct" style=${{ color }}>${res.equity[pi].toFixed(2)}%</div>
                  </div>
                  <div className="subline">
                    <span>${res.double ? "scoop" : "win"} ${res.win[pi].toFixed(2)}%</span>
                    <span>tie ${res.tie[pi].toFixed(2)}%</span>
                    ${!res.exact && html`<span>± ${res.ci95[pi].toFixed(2)}%</span>`}
                  </div>
                  <${HTMini} dist=${res.handType[pi]} cats=${cats} onClick=${() => setOverlay("handTypes")} />
                `}
              </div>
            </div>`;
          })}

          ${blocked && html`<div className="hint" role="status">${blocked.message}</div>`}
          ${view.phase === "failed" && html`<div className="errbox" role="alert">${calc.error.message}</div>`}
          ${view.phase === "stale" && !auto &&
            html`<div className="hint" role="status">Results out of date — press <span className="kbd">Enter</span> or Calculate</div>`}
        </div>

        <div className="panel">
          <h2>Deck</h2>
          <${Deck} usedSet=${usedSet} onPick=${(id) => dispatch({ type: "PICK_CARD", id })} />
        </div>
      </div>

      <div>
        <div className="panel">
          <h2>Tools</h2>
          <div className="toolrow" data-tool="lookup" data-state=${lookupView}>
            <span className="lbl">Pct → hand</span>
            <input type="number" min="0" max="100" value=${pctQ}
              onChange=${(e) => setPctQ(M.clampPct(e.target.value))} />
            ${lookupView !== "failed" && lookup.data && html`
              <span className=${lookupView === "fresh" ? "" : "settling"}>
                <${HandText} str=${lookup.data.hand} />
              </span>
              <span className="chip">${lookup.data.street}</span>
              <button className="btn small ghost" disabled=${lookupView !== "fresh"}
                onClick=${() => dealTo(lookup.data.hand, selP)}>Deal P${selP + 1}</button>`}
            ${lookupView === "failed" && html`<span className="toolmsg">${lookup.error.message}</span>`}
          </div>
          <div className="toolrow" data-tool="finder" data-state=${finder.status}>
            <span className="lbl">Equity → hand</span>
            <input type="number" min="0" max="100" value=${eqQ}
              onChange=${(e) => setEqQ(M.clampPct(e.target.value))} />
            <button className="btn small" onClick=${findEq} disabled=${finderBusy}>
              ${finderBusy && html`<span className="spin" />`}Find
            </button>
            ${finder.status === "ready" && html`
              <span className=${finderFresh ? "" : "settling"}
                title=${finderFresh ? null : "found on a different board — press Find again"}>
                <${HandText} str=${finder.data.hand} />
              </span>
              <span className="chip">= ${finder.data.equity.toFixed(1)}%</span>
              <button className="btn small ghost" disabled=${!finderFresh}
                title=${finderFresh ? null : "found on a different board — press Find again"}
                onClick=${() => dealTo(finder.data.hand, selP)}>Deal P${selP + 1}</button>`}
            ${finder.status === "failed" && html`<span style=${{ color: "var(--danger)", fontSize: 12 }}>${finder.error.message}</span>`}
          </div>
          <div className="toolrow">
            <label className="check">
              <input type="checkbox" checked=${buildRanks} onChange=${(e) => setBuildRanks(e.target.checked)} />
              Board percentiles <span style=${{ color: "var(--text-dim)" }}>(first calc per board is slower)</span>
            </label>
          </div>
          <div className="statusline" data-engine=${status.status}>
            ${status.status === "ready"
              ? html`Preflop rank table: ${info.ranks ? "loaded" : "missing — run plo5calc --gen-ranks"} · ${info.ncpu} threads`
              : status.status === "failed"
                ? html`Engine status unavailable — ${status.error.message}
                    <button className="btn small ghost" style=${{ marginLeft: 8 }} onClick=${loadStatus}>Retry</button>`
                : "Connecting to the engine…"}<br />
            Percentiles: 0 = weakest, 100 = strongest, on the current board.<br />
            Range chains ("flop / turn" filters) keep only that slice of the
            previous street's survivors.<br />
            Type <span className="kbd">A</span><span className="kbd">H</span> for A${SUITSYM.h} ·
            <span className="kbd">Enter</span> calculates · click a dealt card to remove it.
          </div>
        </div>
      </div>
    </div>

    ${overlay === "handTypes" && result && html`<${HandTypesModal} result=${result}
      outdated=${view.outdated} cats=${cats} onClose=${() => setOverlay(null)} />`}
    ${overlay === "quiz" && html`<${QuizModal} onClose=${() => setOverlay(null)} />`}
    ${toast && html`<div className="toast" role="status">${toast}</div>`}
  </div>`;
}

ReactDOM.createRoot(document.getElementById("root")).render(html`<${App} />`);
