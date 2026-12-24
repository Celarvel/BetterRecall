"use strict";

const STATUSES = [
  ["works", "Tested, works as intended"],
  ["fix", "Tested, need fixing"],
  ["deferred", "Deferred"],
  ["next", "Deferred to next round"],
  ["cant", "Can't test"],
  ["changing", "Changing behavior"],
  ["ai", "AI assisted testing"],
];

const PRIORITIES = ["High", "Medium", "Low"];
const rank = (it) => (PRIORITIES.indexOf(it.priority) + PRIORITIES.length + 1) % (PRIORITIES.length + 1);

const page = location.pathname.match(/hand-testing-checklist-(.+)-(\d+)\.html$/);
const state = { data: null, filter: "all", timer: null, dataUrl: "", imgUrl: "" };

function el(tag, attrs, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (k === "class") e.className = v;
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v);
  }
  for (const k of kids) if (k != null) e.append(k);
  return e;
}

function allItems() {
  return state.data.sections.flatMap((s) => s.items);
}

function showSave(text, isError) {
  const s = document.getElementById("save-state");
  s.textContent = text;
  s.classList.toggle("error", !!isError);
}

function scheduleSave() {
  showSave("Saving…");
  clearTimeout(state.timer);
  state.timer = setTimeout(save, 400);
}

async function save() {
  const results = {};
  for (const it of allItems()) results[it.id] = { status: it.status || null, note: it.note || "", images: it.images || [] };
  const extra = { note: state.data.extra.note || "", images: state.data.extra.images || [] };
  try {
    const r = await fetch(state.dataUrl, {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ results, extra }),
    });
    if (!r.ok) throw new Error(await r.text());
    showSave("Saved " + new Date().toLocaleTimeString());
  } catch (e) {
    showSave("Not saved: " + e.message, true);
  }
}

function renderSummary() {
  const items = allItems();
  const done = items.filter((i) => i.status).length;
  const pct = items.length ? Math.round((done * 100) / items.length) : 0;
  document.getElementById("progress-text").textContent = `${done} of ${items.length} checked`;
  document.getElementById("progress-fill").style.height = pct + "%";
  document.getElementById("progress").setAttribute("aria-valuenow", pct);
  const counts = document.getElementById("counts");
  counts.replaceChildren(
    ...STATUSES.map(([v, label]) => el("span", { class: "c-" + v }, `${label}: ${items.filter((i) => i.status === v).length}`)),
    el("span", { class: "c-open" }, `Not tested: ${items.length - done}`),
    ...PRIORITIES.filter((p) => items.some((i) => i.priority === p)).map((p) => el("span", {}, `${p} left: ${items.filter((i) => i.priority === p && !i.status).length}`)),
  );
  const toc = document.getElementById("toc");
  toc.replaceChildren(
    ...state.data.sections.map((s, i) => {
      const n = s.items.filter((it) => it.status).length;
      return el("a", { href: "#sec-" + i, class: n === s.items.length ? "done" : "" }, el("span", {}, s.title), el("span", { class: "n" }, `${n}/${s.items.length}`));
    }),
  );
}

function autosize(t) {
  t.style.height = "auto";
  t.style.height = t.scrollHeight + 2 + "px";
}

async function upload(file) {
  const r = await fetch(state.imgUrl, { method: "POST", headers: { "Content-Type": file.type }, body: file });
  if (!r.ok) throw new Error(await r.text());
  return (await r.json()).name;
}

function composer(target, label, placeholder, big) {
  target.images = target.images || [];
  const thumbs = el("div", { class: "thumbs" });
  const drawThumbs = () => {
    thumbs.replaceChildren(
      ...target.images.map((name) =>
        el("div", { class: "thumb" },
          el("a", { href: `${state.imgUrl.replace(/\/\d+$/, "")}/${name}`, target: "_blank", rel: "noopener", title: "Open full size" },
            el("img", { src: `${state.imgUrl.replace(/\/\d+$/, "")}/${name}`, alt: "Attached image" })),
          el("button", {
            class: "thumb-x",
            "aria-label": "Remove image",
            title: "Remove image",
            onclick: () => {
              target.images = target.images.filter((n) => n !== name);
              drawThumbs();
              scheduleSave();
            },
          }, "\u00d7"),
        ),
      ),
    );
    thumbs.hidden = !target.images.length;
  };
  const addFiles = async (files) => {
    for (const f of files) {
      if (!f.type.startsWith("image/")) continue;
      showSave("Uploading image…");
      try {
        target.images.push(await upload(f));
        drawThumbs();
        scheduleSave();
      } catch (e) {
        showSave("Image not saved: " + e.message, true);
      }
    }
  };
  const note = el("textarea", { class: "note", rows: big ? "8" : "1", placeholder, "aria-label": label });
  note.value = target.note || "";
  note.addEventListener("input", () => {
    target.note = note.value;
    autosize(note);
    scheduleSave();
  });
  note.addEventListener("paste", (e) => {
    const files = [...(e.clipboardData?.items || [])].filter((i) => i.kind === "file" && i.type.startsWith("image/")).map((i) => i.getAsFile());
    if (files.length) {
      e.preventDefault();
      addFiles(files);
    }
  });
  const picker = el("input", { type: "file", accept: "image/png,image/jpeg,image/webp,image/gif", multiple: "", hidden: "" });
  picker.addEventListener("change", () => {
    addFiles([...picker.files]);
    picker.value = "";
  });
  const box = el("div", { class: big ? "composer big" : "composer" },
    thumbs,
    note,
    el("div", { class: "composer-foot" },
      el("button", { class: "add-img", "aria-label": "Add image", title: "Add image (or paste one into the note)", onclick: () => picker.click() }, "+"),
      picker,
    ),
  );
  box.addEventListener("dragover", (e) => e.preventDefault());
  box.addEventListener("drop", (e) => {
    e.preventDefault();
    addFiles([...e.dataTransfer.files]);
  });
  drawThumbs();
  return box;
}

function visible(it) {
  if (state.filter === "all") return true;
  if (state.filter === "open") return !it.status;
  return it.status === state.filter;
}

function renderItem(it) {
  const card = el("article", { class: "card item", "data-status": it.status || "" });
  const opts = el("div", { class: "opts", role: "group", "aria-label": "Result" });
  for (const [v, label] of STATUSES) {
    opts.append(
      el("button", {
        class: "opt",
        "data-v": v,
        "aria-pressed": String(it.status === v),
        onclick: () => {
          it.status = it.status === v ? null : v;
          render();
          scheduleSave();
        },
      }, label),
    );
  }
  const note = composer(it, "Notes for " + it.title, "Notes (what you saw, build, steps)", false);
  const dl = el("dl");
  if (it.steps) dl.append(el("dt", {}, "Steps"), el("dd", {}, it.steps));
  if (it.expect) dl.append(el("dt", {}, "Expected"), el("dd", {}, it.expect));
  card.append(
    el("div", { class: "item-head" }, it.priority ? el("span", { class: "prio prio-" + it.priority.toLowerCase() }, it.priority) : null, el("span", { class: "item-title" }, it.title), it.source ? el("span", { class: "item-source" }, it.source) : null),
    dl,
    opts,
    note,
  );
  return card;
}

function render() {
  renderSummary();
  const host = document.getElementById("sections");
  const active = document.activeElement;
  const keepNote = active && active.tagName === "TEXTAREA";
  if (keepNote) return;
  host.replaceChildren();
  state.data.sections.forEach((s, i) => {
    const items = s.items.filter(visible);
    if (!items.length) return;
    host.append(el("h2", { id: "sec-" + i }, s.title), el("div", { class: "items" }, ...items.map(renderItem)));
  });
  if (state.filter === "all") {
    host.append(
      el("h2", { id: "sec-extra" }, "Additional note"),
      el("div", { class: "card item extra" },
        composer(state.data.extra, "Additional note", "Other bugs found during testing, other behaviors to change, ...", true)),
    );
  }
  requestAnimationFrame(() => document.querySelectorAll("textarea.note").forEach(autosize));
}

async function load() {
  if (!page) {
    document.getElementById("error").hidden = false;
    document.getElementById("error").textContent = "Open this page as /hand-testing-checklist-<version>-<round>.html from the local checklist server.";
    return;
  }
  const [, version, round] = page;
  state.dataUrl = `/data/${encodeURIComponent(version)}/checklist-${round}.json`;
  state.imgUrl = `/data/${encodeURIComponent(version)}/images/${round}`;
  document.title = `Hand-testing checklist ${version} round ${round}`;
  document.getElementById("title").textContent = `BetterRecall ${version}: hand test, round ${round}`;
  try {
    const r = await fetch(state.dataUrl, { cache: "no-store" });
    if (!r.ok) throw new Error(`${r.status} ${await r.text()}`);
    state.data = await r.json();
    for (const s of state.data.sections) s.items.sort((a, b) => rank(a) - rank(b));
  } catch (e) {
    document.getElementById("error").hidden = false;
    document.getElementById("error").textContent = "Could not load the checklist: " + e.message;
    return;
  }
  const d = state.data;
  d.extra = d.extra || { note: "", images: [] };
  document.getElementById("subtitle").textContent = [d.build && `Build ${d.build}`, d.created && `Created ${d.created}`, d.note].filter(Boolean).join(" · ");
  for (const b of document.querySelectorAll(".chip")) {
    b.addEventListener("click", () => {
      state.filter = b.dataset.filter;
      for (const c of document.querySelectorAll(".chip")) c.classList.toggle("selected", c === b);
      render();
    });
  }
  render();
  showSave("Loaded");
}

load();
