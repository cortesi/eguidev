// Static viewer. The manifest is inlined, so the page opens from file://.
(function () {
  "use strict";

  const manifest = JSON.parse(document.getElementById("manifest").textContent);
  const pages = manifest.pages;
  const index = new Map(pages.map((page, position) => [page.id, position]));
  const ORDER = manifest.sizes.map((size) => size.name).concat(["native"]);

  const overlay = document.getElementById("overlay");
  const image = document.getElementById("detail-image");
  const title = document.getElementById("detail-title");
  const caption = document.getElementById("detail-caption");
  const sizes = document.getElementById("sizes");
  const frames = document.getElementById("frames");
  const frameLabel = document.getElementById("frame-label");
  const meta = document.getElementById("meta");

  let position = 0;
  let size = manifest.index_size;
  let frame = 1;
  // The pages that the filter shows, in manifest order. Arrow keys move
  // through these.
  let visible = pages.map((_, position) => position);

  function shotsFor(page, name) {
    return page.shots.filter((shot) => shot.size === name && !shot.thumbnail);
  }

  function sizeOf(page) {
    if (shotsFor(page, size).length > 0) {
      return size;
    }
    const found = ORDER.find((name) => shotsFor(page, name).length > 0);
    return found || size;
  }

  function currentShot() {
    const page = pages[position];
    const shots = shotsFor(page, sizeOf(page));
    if (shots.length === 0) {
      return page.shots[0];
    }
    return shots[Math.min(frame, shots.length) - 1];
  }

  function text(tag, value, className) {
    const node = document.createElement(tag);
    node.textContent = value;
    if (className) {
      node.className = className;
    }
    return node;
  }

  function facts(page, shot) {
    const list = document.createElement("dl");
    const requested = shot.width + " x " + shot.height;
    const observed = Math.round(shot.actual_width) + " x " + Math.round(shot.actual_height);
    const window = shot.size === "native" || observed === requested
      ? observed
      : observed + " (asked " + requested + ")";
    const rows = [
      ["Page", page.id],
      ["Status", page.status],
      ["Script", page.script],
      ["Fixture", page.fixture || "none"],
      ["Window", window],
      ["Scale", shot.scale + "x"],
      ["Frame", shot.frame + " of " + shot.frames + (shot.sampled ? ", sampled" : "")],
      ["Scroll", Math.round(shot.actual_offset) + " pt"],
    ];
    if (page.tags.length > 0) {
      rows.push(["Tags", page.tags.join(", ")]);
    }
    for (const [key, value] of rows) {
      list.appendChild(text("dt", key));
      list.appendChild(text("dd", value));
    }
    for (const [key, value] of Object.entries(page.params)) {
      list.appendChild(text("dt", key));
      list.appendChild(text("dd", String(value)));
    }
    return list;
  }

  function renderMeta(page, shot) {
    meta.replaceChildren();
    meta.appendChild(text("h4", "Facts"));
    meta.appendChild(facts(page, shot));
    meta.appendChild(text("h4", "Layout"));
    if (shot.issues.length === 0) {
      meta.appendChild(text("p", "No layout issues.", "none"));
      return;
    }
    for (const issue of shot.issues) {
      const box = document.createElement("div");
      box.className = "issue";
      box.appendChild(text("div", issue.kind + ": " + issue.message));
      box.appendChild(text("code", issue.widgets.join(", ")));
      meta.appendChild(box);
    }
  }

  function renderSizes(page) {
    sizes.replaceChildren();
    const shown = sizeOf(page);
    for (const name of ORDER) {
      const available = shotsFor(page, name).length > 0;
      if (!available && name === "native") {
        continue;
      }
      const button = document.createElement("button");
      button.textContent = name;
      button.disabled = !available;
      button.setAttribute("aria-pressed", String(name === shown));
      button.addEventListener("click", () => {
        size = name;
        frame = 1;
        render();
      });
      sizes.appendChild(button);
    }
  }

  function render() {
    const page = pages[position];
    const count = shotsFor(page, sizeOf(page)).length;
    frame = Math.min(Math.max(frame, 1), Math.max(count, 1));
    const shot = currentShot();
    title.textContent = page.title;
    caption.textContent = page.caption;
    image.src = shot ? shot.file : "";
    image.alt = page.title + (shot ? ", " + shot.size : "");
    renderSizes(page);
    frames.hidden = count < 2;
    frameLabel.textContent = shot ? shot.frame + " / " + shot.frames : "";
    document.getElementById("prev-frame").disabled = frame <= 1;
    document.getElementById("next-frame").disabled = frame >= count;
    if (shot) {
      renderMeta(page, shot);
    }
    if (location.hash !== "#" + page.id) {
      history.replaceState(null, "", "#" + page.id);
    }
  }

  function open(id) {
    if (!index.has(id)) {
      return;
    }
    position = index.get(id);
    frame = 1;
    overlay.classList.add("open");
    render();
  }

  function close() {
    overlay.classList.remove("open");
    history.replaceState(null, "", location.pathname);
  }

  function move(delta) {
    const list = visible.length > 0 ? visible : pages.map((_, position) => position);
    const at = Math.max(list.indexOf(position), 0);
    position = list[(at + delta + list.length) % list.length];
    frame = 1;
    render();
  }

  function step(delta) {
    const page = pages[position];
    const count = shotsFor(page, sizeOf(page)).length;
    frame = Math.min(Math.max(frame + delta, 1), Math.max(count, 1));
    render();
  }

  function matches(cell, filter) {
    if (filter === "all") {
      return true;
    }
    if (filter === "changed") {
      return cell.dataset.status !== "unchanged";
    }
    const tag = filter.slice("tag:".length);
    return cell.dataset.tags.split(" ").includes(tag);
  }

  function applyFilter(filter) {
    for (const button of document.querySelectorAll("#filters button")) {
      button.setAttribute("aria-pressed", String(button.dataset.filter === filter));
    }
    visible = [];
    for (const cell of document.querySelectorAll(".cell")) {
      const shown = matches(cell, filter);
      cell.hidden = !shown;
      if (shown) {
        visible.push(index.get(cell.dataset.page));
      }
    }
    for (const group of document.querySelectorAll(".group")) {
      group.hidden = group.querySelector(".cell:not([hidden])") === null;
    }
  }

  for (const button of document.querySelectorAll("#filters button")) {
    button.addEventListener("click", () => applyFilter(button.dataset.filter));
  }

  for (const cell of document.querySelectorAll(".cell")) {
    const id = cell.dataset.page;
    cell.addEventListener("click", () => open(id));
    cell.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        open(id);
      }
    });
  }

  document.getElementById("close").addEventListener("click", close);
  document.getElementById("prev-frame").addEventListener("click", () => step(-1));
  document.getElementById("next-frame").addEventListener("click", () => step(1));

  document.addEventListener("keydown", (event) => {
    if (!overlay.classList.contains("open")) {
      return;
    }
    const keys = {
      Escape: close,
      ArrowLeft: () => move(-1),
      ArrowRight: () => move(1),
      "[": () => step(-1),
      "]": () => step(1),
    };
    const action = keys[event.key];
    if (action) {
      event.preventDefault();
      action();
    }
  });

  if (location.hash.length > 1) {
    open(decodeURIComponent(location.hash.slice(1)));
  }
})();
