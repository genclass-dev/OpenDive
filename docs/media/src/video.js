// The demo film's timeline. Everything on screen is a pure function of the film time, so
// frames can be rendered one by one: window.seek(ms). window.DURATION is the length.
// The two desktop scenes replay recorded runs (runs.js) at their recorded event times.
(() => {
  const $ = (id) => document.getElementById(id);
  const c01 = (x) => Math.max(0, Math.min(1, x));
  const ease = (x) => { x = c01(x); return x < 0.5 ? 4 * x * x * x : 1 - Math.pow(-2 * x + 2, 3) / 2; };
  const lerp = (a, b, x) => a + (b - a) * x;
  const span = (t, a, b) => c01((t - a) / (b - a));
  // 0 before a, up to 1 over [a,b], 1 until c, down to 0 over [c,d]
  const trap = (t, a, b, c, d) => Math.min(span(t, a, b), 1 - span(t, c, d));
  const esc = (s) => s.replace(/&/g, "&amp;").replace(/</g, "&lt;");
  const secs = (ms) => (ms / 1000).toFixed(2);

  const T = {
    title: [0, 3400],
    form: { in: 3400, bar: 3900, type0: 4500, type1: 7000, send: 7300, rt0: 7600, slow0: 11300, slowX: 6, out: 20600 },
    exp: { in: 20600, bar: 21000, type0: 21400, type1: 22500, send: 22800, rt0: 23100, slow0: 27300, slowX: 4, out: 37600 },
    safety: [37600, 44200],
    models: [44200, 52000],
    end: [52000, 58000],
  };
  window.DURATION = T.end[1];

  // ---- recorded runs -> action lists -------------------------------------------------
  function program(events) {
    const actions = [], turns = [];
    let total = 0, task = "", said = null;
    for (const { t, e } of events) {
      if (e.Action) actions.push({ line: e.Action.line, ok: e.Action.ok, detail: e.Action.detail, ms: e.Action.ms, end: t, start: Math.max(0, t - e.Action.ms) });
      if (e.Turn) turns.push({ ...e.Turn, end: t });
      if (e.Finished) total = e.Finished.total_ms;
      if (e.Say && e.Say.who === "User") task = e.Say.text;
      if (e.Say && e.Say.who === "Agent") said = { text: e.Say.text, t };
    }
    // When each turn's request went out: the end of the turn before it.
    let from = 0;
    for (const turn of turns) { turn.from = from; turn.firstText = from + turn.first_text_ms; from = turn.end; }
    return { actions, turns, total, task, said };
  }
  const FORM = program(window.RUNS.form);
  const EXP = program(window.RUNS.export);

  function center(el, stage) {
    const r = el.getBoundingClientRect(), s = stage.getBoundingClientRect();
    return [r.left - s.left + r.width / 2, r.top - s.top + r.height / 2];
  }
  function typedTarget(el, stage) {
    const r = el.getBoundingClientRect(), s = stage.getBoundingClientRect();
    return [r.right - s.left - 30, r.top - s.top + r.height / 2];
  }

  // ---- side panel ---------------------------------------------------------------------
  function buildPanel(panel, prog, rows) {
    panel.innerHTML = `<h5>ELAPSED</h5><div class="clock"><span class="c">0.00</span><small>s</small></div><div class="mode"></div><div class="lines"></div><div class="foot"></div>`;
    const lines = panel.querySelector(".lines");
    for (const row of rows) {
      const d = document.createElement("div");
      d.className = "ln" + (row.note ? " note" : "");
      d.innerHTML = `<span class="tx">${row.html}</span><span class="st"></span>`;
      lines.appendChild(d);
      row.el = d;
    }
    lines.style.setProperty("--h", "27px");
    lines.querySelectorAll(".ln").forEach((l) => (l.style.height = "27px"));
  }
  const kw = (line) => { const i = line.indexOf(" "); return i < 0 ? `<b>${esc(line)}</b>` : `<b>${esc(line.slice(0, i))}</b>${esc(line.slice(i))}`; };
  function actionRows(prog, notes) {
    const rows = [];
    prog.turns.forEach((turn, ti) => {
      rows.push({ note: true, at: turn.from + turn.snapshot_ms, html: `${ti === 0 ? "Screen read as text" : "Changes sent"}: ${Math.round(turn.snapshot_ms)} ms, ${turn.observation_chars} characters` });
      rows.push({ note: true, at: turn.firstText, html: `Model starts replying after ${Math.round(turn.first_text_ms)} ms` });
      for (const a of prog.actions.filter((a) => a.end > turn.from && a.end <= turn.end + 0.5)) {
        rows.push({ at: a.start, done: a.end, ok: a.ok, ms: a.ms, html: kw(a.line) });
        if (!a.ok && notes[a.line]) rows.push({ note: true, at: a.end, html: notes[a.line] });
      }
    });
    return rows;
  }
  function drawPanel(panel, prog, rows, rt, mode) {
    panel.querySelector(".c").textContent = secs(Math.max(0, Math.min(rt, prog.total)));
    panel.querySelector(".mode").textContent = mode;
    for (const row of rows) {
      row.el.style.opacity = rt >= row.at ? 1 : 0;
      const st = row.el.querySelector(".st");
      if (row.done === undefined) st.innerHTML = "";
      else if (rt >= row.done) st.innerHTML = row.ok ? `<u>✓</u>${row.ms} ms` : `<em>✗</em>${row.ms} ms`;
      else st.innerHTML = "";
    }
    const acts = prog.actions.filter((a) => a.ok && !a.line.startsWith("done")).length;
    panel.querySelector(".foot").innerHTML = rt >= prog.total
      ? `<b>Done in ${secs(prog.total)} s.</b> ${prog.turns.length} round ${prog.turns.length === 1 ? "trip" : "trips"} to the model, ${acts} actions.`
      : "";
  }

  // ---- a replayed run -----------------------------------------------------------------
  // steps: per action line, what it does on the practice desktop.
  function replay(cfg, rt) {
    const { prog, stage, ring, rip, glow, pill, cap, steps, home } = cfg;
    const live = rt >= 0;
    const running = live && rt < prog.total;
    glow.style.opacity = live ? (running ? 1 : 1 - span(rt, prog.total, prog.total + 500)) : 0;
    pill.style.opacity = live ? 1 : 0;
    let label = "Thinking";
    for (const turn of prog.turns) if (rt >= turn.firstText && rt < turn.end) label = "Working";
    if (rt >= prog.total) label = "Done";
    pill.querySelector(".lbl").textContent = label;
    pill.querySelector(".dot").style.background = label === "Done" ? "#5fd38d" : "#ffb020";

    cfg.reset();
    let pos = home, ripAt = null;
    for (const a of prog.actions) {
      const step = steps(a);
      if (!step) continue;
      const move0 = a.start, move1 = a.start + Math.min(a.ms * 0.4, 70);
      if (rt >= move0 && step.at) {
        const k = ease(span(rt, move0, move1));
        pos = [lerp(pos[0], step.at[0], k), lerp(pos[1], step.at[1], k)];
        if (rt < move1) { /* still gliding */ }
      }
      if (step.at && rt >= move1) pos = step.at;
      const act0 = move1, act1 = Math.max(act0 + 1, a.end - Math.min(a.ms * 0.25, 30));
      if (a.ok && rt >= act0) {
        step.run(span(rt, act0, act1), rt >= a.end);
        if (step.click) ripAt = { at: step.at, k: span(rt, act0, act0 + 260) };
      }
    }
    ring.style.opacity = live ? 1 - span(rt, prog.total + 150, prog.total + 450) : 0;
    ring.style.left = pos[0] + "px";
    ring.style.top = pos[1] + "px";
    if (ripAt && ripAt.k < 1) {
      const d = lerp(26, 74, ripAt.k);
      Object.assign(rip.style, { opacity: 1 - ripAt.k, width: d + "px", height: d + "px", left: ripAt.at[0] - d / 2 + "px", top: ripAt.at[1] - d / 2 + "px" });
    } else rip.style.opacity = 0;
    if (prog.said && rt >= prog.said.t) { cap.textContent = prog.said.text; cap.style.opacity = 1; } else cap.style.opacity = 0;
  }

  function drawBar(bar, t, k, text) {
    const shown = text.slice(0, Math.round(text.length * span(t, k.type0, k.type1)));
    const mark = `<svg viewBox="0 0 24 24" fill="none"><path d="M15.835 4.979A8 8 0 1 1 8.165 4.979" stroke="#FFB020" stroke-width="2.4"/><circle cx="12" cy="4" r="2.6" fill="#FFB020"/></svg>`;
    const caret = `<span class="caret" style="opacity:${Math.floor(t / 450) % 2 || (t > k.type0 && t < k.type1) ? 1 : 0}"></span>`;
    bar.innerHTML = mark + `<span class="txt">` + (shown ? esc(shown) + caret : caret + `<span class="ph">Ask OpenDive to do something</span>`) + `</span><kbd>return</kbd>`;
    bar.style.opacity = trap(t, k.bar, k.bar + 350, k.send, k.send + 250);
    bar.style.transform = `translateY(${lerp(18, 0, ease(span(t, k.bar, k.bar + 350)))}px)`;
  }

  // ---- scene: form --------------------------------------------------------------------
  const s1 = $("s1");
  const formCfg = {
    prog: FORM, stage: s1, ring: $("ring1"), rip: $("rip1"), glow: $("g1"), pill: $("pill1"), cap: $("cap1"), home: [410, 560],
    reset() {
      for (let i = 1; i <= 5; i++) { $("f" + i).textContent = ""; $("f" + i).classList.remove("on"); }
      $("f7").classList.remove("hit");
      $("saved1").style.opacity = 0;
    },
    steps(a) {
      let m = a.line.match(/^type (\d) "(.*)"$/);
      if (m) {
        const el = $("f" + m[1]);
        return { at: typedTarget(el, s1), run: (k, done) => { el.textContent = m[2].slice(0, Math.ceil(m[2].length * k)); el.classList.toggle("on", !done); } };
      }
      if (a.line === "click 7") return { at: center($("f7"), s1), click: true, run: (k, done) => { $("f7").classList.toggle("hit", !done || k < 1); $("saved1").style.opacity = done ? 1 : 0; } };
      return null;
    },
  };
  const formRows = actionRows(FORM, {});
  buildPanel($("p1"), FORM, formRows);

  // ---- scene: export ------------------------------------------------------------------
  const s2 = $("s2");
  const expCfg = {
    prog: EXP, stage: s2, ring: $("ring2"), rip: $("rip2"), glow: $("g2"), pill: $("pill2"), cap: $("cap2"), home: [410, 560],
    reset() {
      $("m1").classList.remove("on"); $("mexp").classList.remove("on");
      $("drop2").style.opacity = 0; $("sheet2").style.opacity = 0; $("dim2").style.opacity = 0;
      $("e5").textContent = ""; $("e5").classList.remove("on"); $("e8").classList.remove("hit");
      $("saved2").style.opacity = 0; $("t2").textContent = "Untitled";
    },
    steps(a) {
      if (a.line === "click 1") return { at: center($("m1"), s2), click: true, run: (k) => { $("m1").classList.add("on"); $("drop2").style.opacity = k >= 1 ? 1 : 0; } };
      if (a.line.startsWith('click "Export')) return { at: center($("mexp"), s2), click: true, run: (k) => {
        $("mexp").classList.add("on");
        if (k >= 1) { $("drop2").style.opacity = 0; $("m1").classList.remove("on"); $("sheet2").style.opacity = 1; $("dim2").style.opacity = 1; $("t2").textContent = "Export"; }
      } };
      const m = a.line.match(/^type 5 "(.*)"$/);
      if (m) return { at: typedTarget($("e5"), s2), run: (k, done) => { $("e5").textContent = m[1].slice(0, Math.ceil(m[1].length * k)); $("e5").classList.toggle("on", !done); } };
      if (a.line === "click 8") return { at: center($("e8"), s2), click: true, run: (k, done) => {
        $("e8").classList.add("hit");
        if (done) { $("sheet2").style.opacity = 0; $("dim2").style.opacity = 0; $("saved2").style.opacity = 1; $("t2").textContent = "Untitled"; }
      } };
      return null;
    },
  };
  const failed = EXP.actions.find((a) => !a.ok);
  const expNotes = failed ? { [failed.line]: `Wrong field name. Failed in ${failed.ms} ms; the model was told.` } : {};
  const expRows = actionRows(EXP, expNotes);
  buildPanel($("p2"), EXP, expRows);

  function desktopScene(el, k, nextIn, cfg, rows, panel, bar, sub, t) {
    el.style.opacity = trap(t, k.in, k.in + 450, k.out - 400, k.out);
    if (t < k.in - 50 || t > k.out + 50) return;
    drawBar(bar, t, k, cfg.prog.task);
    const realEnd = k.slow0 - 500;
    let rt = -1, mode = "";
    if (t >= k.rt0 && t < realEnd) { rt = t - k.rt0; mode = "Real time"; }
    else if (t >= k.slow0) { rt = (t - k.slow0) / k.slowX; mode = `The same run, ${k.slowX}x slower`; }
    replay(cfg, rt);
    drawPanel(panel, cfg.prog, rows, rt, mode);
    panel.style.opacity = span(t, k.in + 200, k.in + 600);
    sub.style.opacity = span(t, k.rt0 - 200, k.rt0 + 200);
  }

  // ---- models -------------------------------------------------------------------------
  const CHIPS = ["OpenAI", "Anthropic", "Gemini", "OpenRouter", "Groq", "Cerebras", "xAI", "Mistral", "DeepSeek", "Together", "Fireworks", "Azure OpenAI", "Ollama", "LM Studio", "llama.cpp", "vLLM", "any OpenAI-compatible URL"];
  $("chips").innerHTML = CHIPS.map((c) => `<span class="chip">${c}</span>`).join("");
  const B = window.BENCH;
  const pick = (f) => B.find((b) => b.file.includes(f));
  const rowsB = [
    ["gpt-6.1-terra", "OpenAI fast tier", pick("terra-fastest")],
    ["gpt-4.1-mini", "", pick("4.1-mini")],
    ["gpt-6.1-terra", "standard tier", pick("terra-default")],
  ].filter((r) => r[2]);
  const maxB = Math.max(...rowsB.map((r) => r[2].first_action_ms)) * 1.08;
  $("bars").innerHTML = rowsB.map((r) => `<div class="brow"><span class="n">${r[0]}<small>${r[1]}</small></span><span class="t"><i data-w="${(r[2].first_action_ms / maxB) * 100}"></i></span><span class="v">${r[2].first_action_ms.toLocaleString("en-US")} ms</span></div>`).join("");
  const runsTotal = rowsB.reduce((n, r) => n + r[2].total, 0), runsOk = rowsB.reduce((n, r) => n + r[2].passed, 0);
  $("fine4").textContent = `Time to the first action, median. Practice desktop, ${runsOk} of ${runsTotal} runs passed. Other services use the same protocol and are not measured here.`;

  // ---- frame --------------------------------------------------------------------------
  window.seek = (t) => {
    // title
    const a = T.title;
    $("s0").style.opacity = trap(t, a[0], a[0] + 200, a[1] - 450, a[1]);
    $("arc").setAttribute("stroke-dashoffset", 100 - 100 * ease(span(t, 250, 1150)));
    $("dot0").setAttribute("opacity", span(t, 1000, 1250));
    $("word").style.opacity = span(t, 500, 1200);
    $("word").style.transform = `translateX(${lerp(-24, 0, ease(span(t, 500, 1300)))}px)`;
    $("tag0").style.opacity = span(t, 1400, 2000);

    desktopScene(s1, T.form, T.exp.in, formCfg, formRows, $("p1"), $("bar1"), $("sub1"), t);
    desktopScene(s2, T.exp, T.safety[0], expCfg, expRows, $("p2"), $("bar2"), $("sub2"), t);

    // safety
    const s = T.safety;
    $("s3").style.opacity = trap(t, s[0], s[0] + 450, s[1] - 450, s[1]);
    ["c1", "c2", "c3"].forEach((id, i) => {
      const k = ease(span(t, s[0] + 500 + i * 350, s[0] + 1000 + i * 350));
      $(id).style.opacity = k; $(id).style.transform = `translateY(${lerp(22, 0, k)}px)`;
    });

    // models
    const m = T.models;
    $("s4").style.opacity = trap(t, m[0], m[0] + 450, m[1] - 450, m[1]);
    document.querySelectorAll("#chips .chip").forEach((c, i) => { c.style.opacity = span(t, m[0] + 400 + i * 70, m[0] + 650 + i * 70); });
    document.querySelectorAll("#bars .brow").forEach((r, i) => {
      const k = span(t, m[0] + 2200 + i * 350, m[0] + 2600 + i * 350);
      r.style.opacity = k;
      r.querySelector("i").style.width = Number(r.querySelector("i").dataset.w) * ease(span(t, m[0] + 2300 + i * 350, m[0] + 3300 + i * 350)) + "%";
    });
    $("fine4").style.opacity = span(t, m[0] + 3600, m[0] + 4100);

    // end
    const e = T.end;
    $("s5").style.opacity = span(t, e[0], e[0] + 500);
    const cmd = 'opendive run "open Notes and start a shopping list"';
    $("term5").innerHTML = `<i>$</i> ${esc(cmd.slice(0, Math.round(cmd.length * span(t, e[0] + 700, e[0] + 2600))))}`;
  };
  window.seek(Number(new URLSearchParams(location.search).get("t") || 0));
  if (new URLSearchParams(location.search).has("play")) {
    const t0 = performance.now();
    const tick = () => { const t = (performance.now() - t0) % window.DURATION; window.seek(t); requestAnimationFrame(tick); };
    tick();
  }
})();
