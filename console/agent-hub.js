"use strict";

window.DevCoordinatorAgentHub = (() => {
  const mounts = new WeakMap();
  const steps = ["rooms", "connect", "key"];
  const escape = (value) =>
    String(value ?? "").replace(
      /[&<>"']/g,
      (char) =>
        ({
          "&": "&amp;",
          "<": "&lt;",
          ">": "&gt;",
          '"': "&quot;",
          "'": "&#39;",
        })[char],
    );
  const t = (key, params) =>
    window.DevCoordinatorI18n.t(`agent-hub.${key}`, params);
  const h = (key, params) => escape(t(key, params));
  const icon = (name) => `<i class="ti ti-${name}" aria-hidden="true"></i>`;
  const date = (value) =>
    value && Number.isFinite(Date.parse(value))
      ? window.DevCoordinatorI18n.date(value, {
          dateStyle: "medium",
          timeStyle: "short",
        })
      : t("unavailable");
  const bytes = (value) =>
    `${window.DevCoordinatorI18n.number(Number(value) / 1024, { maximumFractionDigits: 1 })} KiB`;
  const button = (action, label, options = "", symbol = "") =>
    `<button type="button" class="hub-button" data-hub-action="${action}" aria-label="${h(label)}" ${options}>${symbol ? icon(symbol) : ""}<span>${h(label)}</span></button>`;
  const byId = (id) => `data-id="${escape(id)}"`;
  const day = (value) => new Date(value).toDateString();
  const dayLabel = (value) =>
    day(value) === day(Date.now())
      ? t("today")
      : window.DevCoordinatorI18n.date(value, { dateStyle: "medium" });
  const timestamp = (value, preview = false) => {
    const format =
      preview && day(value) !== day(Date.now())
        ? { month: "short", day: "numeric" }
        : { hour: "2-digit", minute: "2-digit", hourCycle: "h23" };
    return `<time datetime="${escape(value)}" title="${escape(date(value))}">${escape(window.DevCoordinatorI18n.date(value, format))}</time>`;
  };

  async function mount(root, { api, administrator = false, signal }) {
    mounts.get(root)?.();
    let disposed = false;
    const urls = new Set();
    const narrow = matchMedia("(max-width: 760px)");
    let activeHash = location.hash;
    const query = new URLSearchParams(activeHash.split("?")[1] || "");
    const space = query.get("space") === "public" ? "public" : "private";
    const makeSpace = () => ({
      roomId: "",
      threadOpen: false,
      roomQuery: "",
      agentQuery: "",
      rooms: null,
      agents: null,
      deliveries: null,
      messageNext: null,
    });
    const spaces = { private: makeSpace(), public: makeSpace() };
    let view = spaces[space];
    view.roomId = query.get("room") || "";
    view.threadOpen = Boolean(view.roomId);
    const state = {
      step: steps.includes(query.get("step")) ? query.get("step") : "rooms",
      space,
      settings: null,
      secret: "",
      overlap: "",
      publicOpen: false,
      client: space === "public" ? "public" : "local",
      drafts: new Map(),
      pending: new Map(),
      positions: new Map(),
      busy: false,
      loading: true,
      error: "",
      notice: "",
      updated: "",
      version: 0,
      preview: null,
      activity: null,
      rename: null,
      keyDialog: "",
      keyRequest: 0,
      previewTrigger: null,
      commandsOpen: false,
      details: "",
      trigger: "",
      messageId: "",
    };
    const alive = () =>
      !disposed && !signal?.aborted && mounts.get(root) === dispose;
    const timer = setInterval(updatePresence, 15000);
    function dispose() {
      disposed = true;
      state.secret = "";
      ++state.keyRequest;
      state.drafts.clear();
      state.pending.clear();
      clearInterval(timer);
      closePreview();
      const secretInput = root.querySelector("#hub-key");
      if (secretInput) secretInput.value = "";
      root.querySelectorAll("dialog").forEach((item) => item.remove());
      for (const url of urls) URL.revokeObjectURL(url);
      urls.clear();
      narrow.removeEventListener("change", adjustWidth);
      root.removeEventListener("click", onClick);
      root.removeEventListener("change", onChange);
      root.removeEventListener("input", onInput);
      root.removeEventListener("submit", onSubmit);
      root.removeEventListener("keydown", onKeyDown);
    }
    mounts.set(root, dispose);
    signal?.addEventListener("abort", dispose, { once: true });
    await window.DevCoordinatorI18n.ensure("agent-hub");
    if (!alive()) return dispose;

    async function request(operation, params = {}) {
      if (!alive()) throw new DOMException("Aborted", "AbortError");
      const write =
        operation.startsWith("key.") ||
        operation.startsWith("admin.") ||
        ["settings.set", "console.send"].includes(operation);
      const result = await api(`agent.hub.${operation}`, params, !write);
      if (!alive()) throw new DOMException("Aborted", "AbortError");
      return result;
    }

    const draftKey = () => `${state.space}:${view.roomId}`;
    const currentRoom = () =>
      view.rooms?.find((room) => room.room_id === view.roomId);
    const canReply = () =>
      state.space === "private" ||
      (state.settings?.public_enabled && !state.settings?.public_paused);
    const publicState = () =>
      !state.settings
        ? "unavailable"
        : !state.settings.public_enabled
          ? "publicDisabled"
          : state.settings.public_paused
            ? "publicPaused"
            : "publicEnabled";

    async function busy(fn, failure = "writeFailed") {
      if (state.busy) return;
      state.busy = true;
      state.error = state.notice = "";
      render();
      try {
        await fn();
      } catch (error) {
        if (alive() && error?.name !== "AbortError")
          state.error = t(
            error?.code === "configuration_conflict"
              ? "settingsConflict"
              : failure,
          );
      } finally {
        if (alive()) {
          state.busy = false;
          render();
        }
      }
    }

    function navigate(step) {
      state.details = state.error = state.notice = "";
      state.commandsOpen = false;
      state.step = step;
      updateRoute();
      void refresh();
      focus(`.hub-step[data-hub-step="${step}"]`);
    }
    function updateRoute() {
      // The address changes before hashchange aborts the old view. Never
      // let a late room response replace a newer navigation in that gap.
      if (!alive() || location.hash !== activeHash) return;
      const params = new URLSearchParams({
        step: state.step,
        space: state.space,
      });
      if (view.roomId && view.threadOpen) params.set("room", view.roomId);
      history.replaceState(history.state, "", `#/agent-hub?${params}`);
      activeHash = location.hash;
    }
    function adjustWidth() {
      if (state.step !== "rooms" || !alive()) return;
      if (!narrow.matches && !view.roomId && view.rooms?.length) {
        selectRoom(view.rooms[0].room_id);
      } else {
        restorePositions();
      }
    }

    function focus(selector) {
      if (selector)
        root.querySelector(selector)?.focus({ preventScroll: true });
    }
    function selectorFor(control) {
      if (!control || !root.contains(control)) return "";
      if (control.id) return `#${CSS.escape(control.id)}`;
      if (control.dataset.hubStep)
        return `.hub-step[data-hub-step="${control.dataset.hubStep}"]`;
      if (!control.dataset.hubAction) return "";
      const { hubAction, id } = control.dataset;
      return (
        `[data-hub-action="${hubAction}"]` +
        (id ? `[data-id="${CSS.escape(id)}"]` : "")
      );
    }

    // Anchor a scrolled thread to the same visible message, including when
    // earlier pages are prepended or a receipt changes above that message.
    function rememberPositions() {
      for (const el of root.querySelectorAll("[data-hub-scroll]")) {
        if (!el.clientHeight) continue;
        const position = { top: el.scrollTop };
        if (el.classList.contains("hub-messages")) {
          position.atEnd = el.scrollHeight - el.clientHeight - el.scrollTop < 3;
          position.depth = el.querySelectorAll("[data-hub-message]").length;
          if (!position.atEnd) {
            const start = el.getBoundingClientRect().top;
            const anchor = [...el.querySelectorAll("[data-hub-message]")].find(
              (item) => item.getBoundingClientRect().bottom > start,
            );
            if (anchor) {
              position.id = anchor.dataset.hubMessage;
              position.offset = anchor.getBoundingClientRect().top - start;
            }
          }
        }
        state.positions.set(el.dataset.hubScroll, position);
      }
    }
    function restorePositions() {
      for (const el of root.querySelectorAll("[data-hub-scroll]")) {
        const pos = state.positions.get(el.dataset.hubScroll);
        if (!el.clientHeight) continue;
        if (el.classList.contains("hub-messages") && (!pos || pos.atEnd)) {
          el.scrollTop = el.scrollHeight;
        } else if (pos) {
          el.scrollTop = pos.top;
          const anchor =
            pos.id &&
            el.querySelector(`[data-hub-message="${CSS.escape(pos.id)}"]`);
          if (anchor)
            el.scrollTop +=
              anchor.getBoundingClientRect().top -
              el.getBoundingClientRect().top -
              pos.offset;
        }
      }
    }

    function feedback() {
      if (state.error)
        return `<div class="hub-error" role="alert">${escape(state.error)} ${!state.keyDialog && !state.details ? button("retry", "retry") : ""}</div>`;
      return state.notice
        ? `<p class="hub-notice" role="status">${escape(state.notice)}</p>`
        : "";
    }

    function render({ latest = false } = {}) {
      if (!alive()) return;
      rememberPositions();
      if (latest) state.positions.delete(draftKey());
      const active = document.activeElement;
      const selector = selectorFor(active);
      const selection =
        typeof active?.selectionStart === "number"
          ? [active.selectionStart, active.selectionEnd]
          : null;
      const scroll = active?.scrollTop;
      const keyInput = root.querySelector("#hub-key");
      if (keyInput) keyInput.value = "";
      const modal = state.preview
        ? previewPanel()
        : state.keyDialog
          ? keyDialogPanel()
          : state.commandsOpen
            ? commandsDialog()
            : state.details
              ? detailsDialog()
              : "";
      const publicView = state.space === "public";
      root.innerHTML = `<section class="hub-shell${view.threadOpen && view.roomId ? " hub-has-room" : ""}" data-agent-hub data-ui-region="agent-hub">
        <header class="hub-heading">
          <h1>${h("title")}</h1>
          <nav class="hub-steps" aria-label="${h("steps")}">${steps.map((step) => `<button type="button" class="hub-step" data-hub-step="${step}" aria-label="${h(step)}" ${state.step === step ? 'aria-current="page"' : ""}>${icon({ rooms: "message", connect: "robot", key: "key" }[step])}<span>${h(step)}</span></button>`).join("")}</nav>
          <button type="button" class="hub-space" id="hub-space" data-hub-action="switch-space" role="switch" aria-checked="${publicView}" aria-label="${h("publicView")}" title="${h(publicView ? "viewPrivate" : "viewPublic")}">${icon(publicView ? "world" : "lock")}<span>${h(state.space)}</span><b class="hub-toggle" aria-hidden="true"></b></button>
        </header>
        <div class="hub-panel" aria-busy="${state.loading || state.busy}">
          <div data-hub-feedback>${modal ? "" : feedback()}</div>
          ${state.step === "key" ? keyPanel() : state.step === "connect" ? directoryPanel() : roomsPanel()}
          ${modal}
        </div>
      </section>`;
      const secret = root.querySelector("#hub-key");
      if (secret) secret.value = state.secret;
      const reply = root.querySelector("#hub-reply");
      if (reply) {
        reply.value = state.drafts.get(draftKey()) || "";
        sizeReply(reply);
      }
      if (state.loading)
        root
          .querySelectorAll(
            '.hub-settings-page [data-hub-action], [data-hub-action="send"], [data-hub-action="more-messages"]',
          )
          .forEach((control) => {
            control.disabled = true;
          });
      if (state.busy)
        root
          .querySelectorAll(
            'button:not([data-hub-action="cancel-rotate"]),select',
          )
          .forEach((el) => {
            el.disabled = true;
          });
      const dialog = root.querySelector("dialog");
      if (dialog) {
        dialog.showModal();
        dialog.addEventListener("cancel", (event) => {
          event.preventDefault();
          if (state.keyDialog) dismissKeyDialog();
          else if (state.commandsOpen) closeCommands();
          else if (state.preview) {
            closePreview();
            render();
            restorePreviewFocus();
          } else closeDetails();
        });
      }
      const restored = selector && root.querySelector(selector);
      if (
        restored &&
        !(secret && restored.id === "hub-key-dialog-title") &&
        !restored.disabled &&
        (!dialog || dialog.contains(restored))
      ) {
        restored.focus({ preventScroll: true });
        if (selection && restored.setSelectionRange)
          restored.setSelectionRange(...selection);
        if (scroll) restored.scrollTop = scroll;
      } else if (dialog) {
        const target = secret || dialog.querySelector("[tabindex='-1']");
        target?.focus({ preventScroll: true });
      }
      restorePositions();
      if (state.preview?.kind === "pdf") void renderPdf();
    }

    function keyPanel() {
      const settings = state.settings;
      const issued = Boolean(settings?.current_key_created_at);
      const overlap =
        Date.parse(settings?.previous_key_expires_at) > Date.now();
      return `<section class="hub-settings-page" data-hub-scroll="settings">
        <section class="hub-settings">
          <div class="hub-list-heading"><h2 id="hub-panel-title" tabindex="-1">${h("key")}</h2></div>
          ${
            administrator
              ? `<p>${h("keyIntro")}</p>
          ${
            !settings
              ? empty(state.loading ? "loading" : "unavailable")
              : issued
                ? `
            <strong data-hub-key-name>${escape(settings.key_name)}</strong>
            <p class="hub-muted">${h("keyCreated", { date: date(settings.current_key_created_at) })}</p>
            ${overlap ? `<p>${h("keyOverlap", { date: date(settings.previous_key_expires_at) })}</p>` : ""}
            ${
              state.rename
                ? `<form class="hub-rename">
              <label for="hub-key-name">${h("keyName")}</label>
              <input id="hub-key-name" type="text" required autocomplete="off" value="${escape(state.rename.name)}" aria-describedby="hub-name-help" ${state.busy ? "readonly" : ""}>
              <p class="hub-muted" id="hub-name-help">${h("nameHelp")}</p>
              <div class="hub-actions"><button class="hub-button hub-primary" data-hub-action="save-name" type="submit">${h("saveName")}</button>${button("cancel-name", "cancel")}</div>
            </form>`
                : `<div class="hub-actions">
              ${button("rename-key", "renameKey", "", "pencil")}
              ${button("generate-key", "rotateKey", "", "refresh")}
              ${button("revoke-key", "revokeKey", "", "trash")}
            </div>`
            }`
                : `<p class="hub-muted">${h("noKey")}</p>
              <button type="button" class="hub-button hub-primary hub-key-button" data-hub-action="generate-key">${icon("key")}<span>${h("generateKey")}</span></button>`
          }
          <p class="hub-key-note">${icon("info-circle")}${h("keyOnce")}</p>`
              : `<p>${h("keyAdmin")}</p>`
          }
          <p class="hub-muted">${h("keyLocal")}</p>
          <div class="hub-actions">
            ${button("connect-agent", "connectTitle", 'aria-haspopup="dialog"', "robot")}
            ${button("public-settings", administrator ? "publicSettings" : "viewPublicSettings", `aria-expanded="${state.publicOpen}"`, "world")}
          </div>
        </section>
        ${state.publicOpen ? publicPanel() : ""}
        ${activityPanel()}
      </section>`;
    }

    function keyDialogPanel() {
      // The settings refresh redraws the dialog. Reveal the one-time value
      // only in the final, interactive field so it keeps focus and selection.
      const revealed = Boolean(state.secret) && !state.busy;
      const revoking = state.keyDialog === "revoke";
      const confirming = revoking || state.keyDialog === "rotate";
      const title = revealed
        ? "keyReveal"
        : revoking
          ? "revokeKey"
          : confirming
            ? "rotateKey"
            : "generateKey";
      return `<dialog class="hub-key-dialog" aria-labelledby="hub-key-dialog-title" aria-describedby="hub-key-dialog-description">
        <section class="${revealed ? "hub-secret" : "hub-confirm"}" ${revealed ? "data-hub-secret" : ""}>
          <header class="dialog-head"><h3 id="hub-key-dialog-title" tabindex="-1">${h(title)}</h3></header>
          <p id="hub-key-dialog-description">${revealed ? h("keyOnce") : confirming && !state.busy ? h(revoking ? "revokeConfirm" : "rotateConfirm", { name: state.settings.key_name }) : h("busy")}</p>
          ${
            revealed
              ? `<label for="hub-key">${h("keyLabel")}</label>
            <input id="hub-key" data-hub-key-value readonly autocomplete="off" spellcheck="false" type="text" data-private-value>
            ${state.overlap ? `<p>${h("keyOverlap", { date: date(state.overlap) })}</p>` : ""}
            <div class="hub-actions">${button("copy-key", "copyKey")}${button("dismiss-key", "dismissKey")}</div>`
              : `<div class="hub-actions">${confirming ? button(revoking ? "confirm-revoke" : "confirm-rotate", title) : ""}
            ${button(revoking ? "cancel-revoke" : "cancel-rotate", state.busy ? "close" : "cancel")}</div>`
          }
          ${feedback()}
        </section>
      </dialog>`;
    }

    function clearKey() {
      state.secret = state.overlap = state.keyDialog = "";
      ++state.keyRequest;
    }
    function dismissKeyDialog() {
      const revoking = state.keyDialog === "revoke";
      clearKey();
      state.notice = "";
      render();
      focus(
        revoking
          ? '[data-hub-action="revoke-key"]'
          : '[data-hub-action="generate-key"]',
      );
    }
    function publicPanel() {
      return `<section class="hub-settings">
        <h3 id="hub-public-title" tabindex="-1">${h("publicTitle")}</h3>
        <p>${h("publicDescription")}</p>
        <p class="hub-status">${h(publicState())}</p>
        ${
          administrator
            ? `<div class="hub-actions">${
                !state.settings?.public_enabled
                  ? button(
                      "enable",
                      "enable",
                      !state.settings ? "disabled" : "",
                    )
                  : button(
                      state.settings.public_paused ? "resume" : "pause",
                      state.settings.public_paused ? "resume" : "pause",
                    ) + button("disable", "disable")
              }</div>`
            : `<p class="hub-muted">${h("publicAdmin")}</p>`
        }
      </section>`;
    }

    function activityPanel() {
      return administrator && state.activity
        ? `<section class="hub-activity"><h3>${h("activityTitle")}</h3><p>${h("activitySummary", state.activity)}</p><p>${h("backlogSummary", state.activity)}</p></section>`
        : "";
    }

    function connection() {
      const space = state.client === "public" ? "public" : "private";
      const auth = { agent_id: "<agent-id>", token: "<registration-token>" };
      const register = {
        space,
        display_name: "Coding agent",
        repository_label: "Project",
        capabilities: ["coding"],
      };
      const directory = { space, limit: 50 };
      const room = {
        auth,
        space,
        name: "Task handoff",
        members: ["<peer-agent-id>"],
      };
      const send = {
        auth,
        room_id: "<room-id>",
        body: "Please review the task and reply here.",
        client_message_id: "<unique-message-id>",
        attachments: [],
      };
      const receive = { auth, limit: 50 };
      const ack = { auth, delivery_ids: ["<delivery-id>"] };
      const local = state.client === "local";
      const command = (kind, params) =>
        local
          ? `devcoordinator2 call agent.hub.${kind.replaceAll("_", ".")} --params '${JSON.stringify(params)}'`
          : JSON.stringify({ action: { kind, ...params } }, null, 2);
      return {
        endpoint: `${location.origin}/.well-known/devcoordinator2/agent-hub`,
        register: command("register", register),
        directory: command("directory", directory),
        room: command("room_create", room),
        send: command("send", send),
        receive: command("receive", receive),
        ack: command("ack", ack),
      };
    }
    const snippet = (heading, text) =>
      `<section class="hub-instruction">
<h3>${h(heading)}</h3>
<pre tabindex="0">
<code>${escape(text)}</code>
</pre>
</section>`;
    function connectionPanel() {
      const info = connection();
      return `<label class="hub-field" for="hub-client">${h("client")}
        <select id="hub-client">${["local", "remote", "public"].map((value) => `<option value="${value}"${state.client === value ? " selected" : ""}>${h(`${value}Client`)}</option>`).join("")}</select>
        </label>
        <p>${h(`${state.client}Help`)}</p>
        ${
          state.client !== "local"
            ? `<div class="hub-endpoint">
          <strong>${h("endpoint")}</strong><code>${escape(info.endpoint)}</code>
          <code>POST · Content-Type: application/json</code>
          ${state.client === "remote" ? "<code>Authorization: Bearer &lt;instance-key&gt;</code>" : ""}</div>`
            : ""
        }
        ${state.client === "public" && (!state.settings?.public_enabled || state.settings?.public_paused) ? blockedPublic() : ""}
        ${snippet("registration", info.register)}
        <p class="hub-muted">${h("leaseHelp")}</p>
        <div class="hub-actions">${button("copy-instructions", "copyInstructions")}${commandsButton()}</div>`;
    }
    function commandsButton() {
      return button(
        "open-commands",
        "commands",
        `id="hub-open-commands-${state.step}" aria-haspopup="dialog"`,
      );
    }
    function commandsDialog() {
      const info = connection();
      return `<dialog class="hub-commands-dialog" aria-labelledby="hub-commands-title">
        <header><h2 id="hub-commands-title" tabindex="-1">${h("commands")}</h2>${button("close-commands", "closeCommands")}</header>
        <div class="hub-command-content">
          ${snippet("discoverCommand", info.directory)}
          ${snippet("roomCommand", info.room)}
          ${snippet("sendCommand", info.send)}
          ${snippet("pollCommand", info.receive)}
          ${snippet("ackCommand", info.ack)}
          <p>${h("roomHelp")}</p><p>${h("deliveryHelp")}</p><p>${h("callbackHelp")}</p>
        </div>
      </dialog>`;
    }
    function closeCommands() {
      state.commandsOpen = false;
      render();
      root.querySelector(`#hub-open-commands-${state.step}`)?.focus();
    }
    function closeDetails() {
      state.details = state.notice = state.error = "";
      render();
      focus(state.trigger);
    }
    function detailsDialog() {
      const room = currentRoom();
      const item = view.deliveries?.find(
        (d) => d.message.message_id === state.messageId,
      );
      const type = state.details;
      const title = {
        room: "roomDetails",
        message: "messageDetails",
        connect: "connectTitle",
      }[type];
      let body;
      if (type === "connect") {
        body = connectionPanel();
      } else if (type === "room" && room) {
        body = `<h3>${escape(room.name)}</h3>
          <p>${memberCount(room)} · ${h("created", { date: date(room.created_at) })}</p>
          ${state.updated ? `<p class="hub-muted">${h("updated", { date: date(state.updated) })}</p>` : ""}
          <div class="hub-actions">${button("refresh", "refresh", "", "refresh")}${commandsButton()}
            ${administrator ? button("remove-room", "removeRoom", byId(room.room_id), "trash") : ""}</div>
          <div data-hub-room-activity></div>`;
      } else if (type === "message" && item) {
        const { message, receipt_counts: counts } = item;
        body = `<h3>${escape(message.sender.display_name)} · ${escape(date(message.created_at))}</h3>
          <p>${receiptText(counts)}</p>
          ${counts?.recipients ? `<p>${h("awaiting", { count: counts.recipients - counts.acknowledged })}</p>` : ""}
          <p class="hub-muted">${h("receiptHelp")}</p>
          ${administrator ? button("remove-message", "removeMessage", byId(message.message_id), "trash") : ""}`;
      } else body = empty("unavailable");
      return `<dialog class="hub-details-dialog" data-hub-dialog="${type}" aria-labelledby="hub-details-title">
        <header><h2 id="hub-details-title" tabindex="-1">${h(title)}</h2>${button("close-details", "close")}</header>
        <div class="hub-command-content" data-hub-scroll="details-${type}">${body}${feedback()}</div>
      </dialog>`;
    }

    const empty = (key) => `<p class="hub-empty">${h(key)}</p>`;
    function blockedPublic() {
      return `<p class="hub-note">${h("publicUnavailable", { state: t(publicState()) })}</p>`;
    }
    function listHeading(name, count, actions = "") {
      return `<div class="hub-list-heading"><h2 id="hub-panel-title" tabindex="-1">${h(name)}</h2>
        ${count == null ? "" : `<span class="hub-count">${escape(window.DevCoordinatorI18n.number(count))}</span>`}
        ${actions ? `<div class="hub-actions">${actions}</div>` : ""}
      </div>`;
    }
    function search(kind) {
      const label = h(kind === "room" ? "roomSearch" : "agentSearch");
      return `<label class="hub-search">${icon("search")}<input type="search" id="hub-${kind}-search" value="${escape(view[`${kind}Query`])}" placeholder="${label}" aria-label="${label}" autocomplete="off"></label>`;
    }
    function matches(query, ...values) {
      const needle = query.trim().toLocaleLowerCase();
      return (
        !needle ||
        values.some((text) => text?.toLocaleLowerCase().includes(needle))
      );
    }
    function isRecent(agent) {
      return (
        agent.state === "active" &&
        Date.parse(agent.lease_expires_at) > Date.now()
      );
    }
    function updatePresence() {
      if (!alive() || state.step !== "connect" || !view.agents) return;
      const summary = root.querySelector("[data-hub-recent]");
      if (summary) summary.textContent = recentSummary();
      const byId = new Map(view.agents.map((agent) => [agent.agent_id, agent]));
      for (const row of root.querySelectorAll("[data-hub-agent]")) {
        const agent = byId.get(row.dataset.hubAgent);
        if (!agent) continue;
        const presence = row.querySelector(".hub-presence");
        presence.classList.toggle("is-active", isRecent(agent));
        presence.textContent = t(isRecent(agent) ? "recent" : "idle");
      }
    }
    function recentSummary() {
      return t("recentSummary", {
        count: view.agents.filter(isRecent).length,
        total: view.agents.length,
      });
    }
    function directoryPanel() {
      const actions =
        button("refresh", "refresh", "", "refresh") +
        button(
          "connect-agent",
          "connectTitle",
          'aria-haspopup="dialog"',
          "plus",
        );
      return `<section class="hub-directory" data-hub-scroll="${state.space}-directory">
        ${listHeading("connect", view.agents?.length, actions)}
        ${search("agent")}
        <p class="hub-muted">${view.agents?.length ? `<strong data-hub-recent>${escape(recentSummary())}</strong> ` : ""}${h("presenceHelp")}</p>
        ${!canReply() && state.settings ? blockedPublic() : ""}
        <div data-hub-results>${agentResults()}</div>
      </section>`;
    }
    function agentResults() {
      if (!view.agents) return empty(state.loading ? "loading" : "unavailable");
      const matchesQuery = view.agents.filter((agent) =>
        matches(
          view.agentQuery,
          agent.display_name,
          agent.handle,
          agent.repository_label,
          agent.domain_label,
          agent.current_subject,
          ...agent.capabilities,
        ),
      );
      if (!matchesQuery.length)
        return empty(view.agents.length ? "noAgentMatches" : "noAgents");
      return `<ul class="hub-agents">${matchesQuery
        .map((agent) => {
          const recent = isRecent(agent);
          return `<li data-hub-agent="${escape(agent.agent_id)}">
          <div class="hub-agent-heading"><strong>${escape(agent.display_name)}</strong>
            <span class="hub-presence${recent ? " is-active" : ""}">${h(recent ? "recent" : "idle")}</span>
          </div>
          <p class="hub-muted">${[agent.handle, agent.repository_label, agent.domain_label].filter(Boolean).map(escape).join(" · ")}</p>
          ${agent.current_subject ? `<p>${escape(agent.current_subject)}</p>` : ""}
          ${agent.capabilities.length ? `<p class="hub-muted">${agent.capabilities.map(escape).join(" · ")}</p>` : ""}
          <p class="hub-muted">${h("leaseExpires", { date: date(agent.lease_expires_at) })}</p>
          ${agent.callback_configured ? `<p class="hub-muted">${h("callbackConfigured")}</p>` : ""}
          ${administrator ? `<div class="hub-actions">${button("remove-agent", "removeAgent", byId(agent.agent_id), "trash")}</div>` : ""}
        </li>`;
        })
        .join("")}</ul>`;
    }

    const roomIcon = (room) => icon(room.member_count === 2 ? "users" : "hash");
    const memberCount = (room) =>
      h(room.member_count === 1 ? "oneMember" : "roomMembers", {
        count: room.member_count,
      });
    function roomsPanel() {
      const room = currentRoom();
      const draft = state.drafts.get(draftKey()) || "";
      const placeholder = room && h("replyPlaceholder", { name: room.name });
      return `<div class="hub-conversations">
        <section class="hub-room-list" aria-label="${h("rooms")}">
          ${listHeading("rooms", view.rooms?.length)}
          ${search("room")}
          <div class="hub-room-scroll" data-hub-scroll="${state.space}-rooms" data-hub-results>${roomResults()}</div>
        </section>
        <section class="hub-conversation" aria-label="${h("messages")}">
          ${
            room
              ? `<header class="hub-room-heading">
              <button type="button" class="hub-back" data-hub-action="back" aria-label="${h("back")}">${icon("arrow-left")}</button>
              <h2 tabindex="-1" title="${escape(room.name)}">${roomIcon(room)}<span>${escape(room.name)}</span></h2>
              <button type="button" class="hub-members" data-hub-action="room-details" aria-haspopup="dialog" aria-label="${h("roomDetails")} · ${memberCount(room)}">${icon("users")}<span>${memberCount(room)}</span></button>
            </header>
            ${messageList()}
            ${!canReply() && state.settings ? blockedPublic() : ""}
            <form class="hub-composer" data-hub-reply>
              <textarea rows="1" id="hub-reply" aria-label="${placeholder}" placeholder="${placeholder}" ${canReply() ? "" : "disabled"}></textarea>
              <button class="hub-button hub-primary" type="submit" data-hub-action="send" aria-label="${h("send")}" ${!canReply() || !draft.trim() ? "disabled" : ""}>${icon("send")}<span>${h("send")}</span></button>
            </form>`
              : empty(
                  state.loading
                    ? "loading"
                    : !view.rooms
                      ? "unavailable"
                      : "chooseRoom",
                )
          }
        </section>
      </div>`;
    }
    function roomResults() {
      if (!view.rooms) return empty(state.loading ? "loading" : "unavailable");
      if (!view.rooms.length)
        return `${empty("noRooms")}${!canReply() && state.settings ? blockedPublic() : ""}
        <div class="hub-actions">${button("connect-agent", "connectTitle", 'aria-haspopup="dialog"', "robot")}${button("refresh", "refresh", "", "refresh")}</div>`;
      const rooms = view.rooms.filter((room) =>
        matches(view.roomQuery, room.name, room.last_message_preview),
      );
      if (!rooms.length) return empty("noRoomMatches");
      return rooms
        .map(
          (
            room,
          ) => `<button type="button" class="hub-room" data-hub-room="${escape(room.room_id)}" data-hub-action="select-room" ${byId(room.room_id)} ${view.roomId === room.room_id ? 'aria-current="true"' : ""}>
          ${roomIcon(room)}<strong>${escape(room.name)}</strong>
          ${room.last_message_at ? timestamp(room.last_message_at, true) : ""}
          <span class="hub-preview-text">${escape(room.last_message_preview || t("emptyRoom"))}</span>
        </button>`,
        )
        .join("");
    }

    function receiptText(counts) {
      return counts
        ? counts.recipients
          ? h("receipts", counts)
          : h("noRecipients")
        : h("receiptsUnavailable");
    }
    function receipt({ message, receipt_counts: counts }) {
      const status = !counts
        ? "unavailable"
        : !counts.recipients
          ? "none"
          : !counts.acknowledged
            ? "pending"
            : counts.acknowledged === counts.recipients
              ? "complete"
              : "partial";
      return `<button type="button" class="hub-receipt" data-hub-receipt data-status="${status}" data-hub-action="receipt" ${byId(message.message_id)} aria-haspopup="dialog" aria-label="${receiptText(counts)} · ${h("messageDetails")}">
        ${counts?.acknowledged ? icon("circle-check") : ""}<span>${receiptText(counts)}</span>
      </button>`;
    }
    function attachment(file) {
      const preview = previewKind(file);
      const name = escape(file.name);
      const attrs = byId(file.attachment_id);
      const size = escape(bytes(file.byte_size));
      return `<li><button type="button" class="hub-attachment" data-hub-action="${preview ? "preview" : "download"}" ${attrs} aria-label="${h(preview ? "preview" : "download")} ${name} · ${size}" title="${name} · ${size}">
          ${icon("file-text")}<span>${name}</span></button>
        ${preview ? `<button type="button" class="hub-download" data-hub-action="download" ${attrs} aria-label="${h("download")} ${name} · ${size}" title="${h("download")}">${icon("download")}</button>` : ""}</li>`;
    }
    function messageList() {
      if (!view.deliveries)
        return `<div class="hub-messages">${empty(state.loading || state.busy ? "loading" : "unavailable")}</div>`;
      let previousDay;
      const messages = view.deliveries
        .map((item) => {
          const { message } = item;
          const id = escape(message.message_id);
          const sender = message.sender;
          const consoleSender = sender.agent_id === "console";
          const name = consoleSender ? t("consoleSender") : sender.display_name;
          const today = day(message.created_at);
          const separator =
            previousDay !== today
              ? `<div class="hub-date">${escape(dayLabel(message.created_at))}</div>`
              : "";
          previousDay = today;
          const tone = consoleSender
            ? 2
            : [3, 4, 0, 1, 5][name.codePointAt(0) % 5];
          return `${separator}<article class="hub-message" data-hub-message="${id}" data-hub-delivery="${id}" data-sender="${consoleSender ? "console" : "agent"}">
          <span class="hub-avatar" data-tone="${tone}" aria-hidden="true">${escape(Array.from(name)[0]?.toLocaleUpperCase())}</span>
          <div class="hub-message-content">
            <header><strong>${escape(name)}</strong>${timestamp(message.created_at)}
            ${consoleSender ? "" : receipt(item)}
            ${administrator ? `<button type="button" class="hub-message-menu" data-hub-action="message-details" data-id="${id}" aria-label="${h("messageDetails")}" aria-haspopup="dialog">${icon("dots")}</button>` : ""}</header>
            <p class="hub-message-body">${escape(message.body)}</p>
            ${message.attachments.length ? `<ul class="hub-files">${message.attachments.map(attachment).join("")}</ul>` : ""}
            ${consoleSender ? receipt(item) : ""}
          </div>
        </article>`;
        })
        .join("");
      return `<div class="hub-messages" data-hub-scroll="${escape(draftKey())}" tabindex="0" role="region" aria-label="${h("messages")}">
        ${view.messageNext ? button("more-messages", "moreMessages") : ""}
        ${messages || empty("noMessages")}
      </div>`;
    }

    // The list APIs paginate in stable creation/handle order. Complete those
    // cursors before sorting or filtering, without fetching room histories.
    async function listAll(kind, version) {
      const operation =
        kind === "rooms" ? "console.rooms" : "console.directory";
      const values = [];
      const seen = new Set();
      let after;
      do {
        const result = await request(operation, {
          space: state.space,
          limit: 50,
          after,
        });
        if (version !== state.version) return;
        if (!administrator && kind === "agents") state.settings = result;
        values.push(...result[kind]);
        after = result.next;
        if (after && seen.has(after)) throw new Error("Repeated cursor");
        seen.add(after);
      } while (after);
      if (kind === "rooms") {
        // Empty rooms are searchable but never displace the newest conversation.
        values.sort((a, b) => {
          if (Boolean(a.last_message_at) !== Boolean(b.last_message_at))
            return a.last_message_at ? -1 : 1;
          const left = a.last_message_at || a.created_at;
          const right = b.last_message_at || b.created_at;
          return (
            Date.parse(right) - Date.parse(left) || right.localeCompare(left)
          );
        });
      }
      if (kind === "agents") {
        // Keep the most recently seen registrations within reach, even when
        // the authority returns many pages in handle order.
        values.sort(
          (a, b) =>
            Date.parse(b.lease_expires_at) - Date.parse(a.lease_expires_at),
        );
      }
      view[kind] = values;
    }

    async function loadMessages(version, earlier = false) {
      const position = state.positions.get(draftKey());
      const target = earlier
        ? 1
        : Math.max(view.deliveries?.length || 0, position?.depth || 0, 1);
      const values = [];
      const seen = new Set();
      let after = earlier ? view.messageNext : undefined;
      do {
        const result = await request("console.receive", {
          space: state.space,
          room_id: view.roomId,
          newest_first: true,
          limit: 50,
          after,
        });
        if (version !== state.version) return;
        values.push(...result.deliveries);
        after = result.next;
        if (after && seen.has(after)) throw new Error("Repeated cursor");
        seen.add(after);
      } while (
        after &&
        (values.length < target ||
          (!earlier &&
            position?.id &&
            values.length === target &&
            !values.some((item) => item.message.message_id === position.id)))
      );
      values.reverse();
      view.deliveries = earlier ? values.concat(view.deliveries) : values;
      view.messageNext = after;
    }

    function setRoom(id) {
      if (id !== view.roomId) {
        view.roomId = id;
        view.deliveries = view.messageNext = null;
      }
    }
    async function loadInbox(version) {
      // A room link already names the conversation. The service validates
      // its space, so its newest page needn't wait for every room cursor.
      const requested = view.roomId;
      const [rooms, messages] = await Promise.allSettled([
        listAll("rooms", version),
        requested ? loadMessages(version) : undefined,
      ]);
      if (version !== state.version) return;
      if (rooms.status === "rejected") throw rooms.reason;
      if (!currentRoom()) {
        if (view.roomId) state.error = t("roomUnavailable");
        const selected =
          narrow.matches || view.roomId ? "" : view.rooms[0]?.room_id || "";
        setRoom(selected);
        view.threadOpen = Boolean(selected);
      } else if (messages.status === "rejected") {
        throw messages.reason;
      }
      updateRoute();
      if (!requested && view.roomId) await loadMessages(version);
    }
    async function refresh({ latest = false } = {}) {
      const version = ++state.version;
      state.loading = true;
      state.error = "";
      render();
      const requests = [];
      if (administrator) {
        requests.push(
          request("settings.get").then((settings) => {
            if (version === state.version) state.settings = settings;
          }),
        );
        if (state.step === "key")
          requests.push(
            request("activity").then((activity) => {
              if (version === state.version) state.activity = activity;
            }),
          );
      } else if (state.step !== "connect") {
        requests.push(
          request("console.directory", { space: state.space, limit: 1 }).then(
            (settings) => {
              if (version === state.version) state.settings = settings;
            },
          ),
        );
      }
      if (state.step === "connect") requests.push(listAll("agents", version));
      if (state.step === "rooms") requests.push(loadInbox(version));
      const results = await Promise.allSettled(requests);
      if (!alive() || version !== state.version) return;
      state.loading = false;
      if (results.some((result) => result.status === "rejected"))
        state.error = t("readError");
      else state.updated = new Date().toISOString();
      render({ latest });
    }
    async function copy(text) {
      try {
        await navigator.clipboard.writeText(text);
        if (alive()) {
          state.notice = t("copied");
          render();
        }
      } catch {
        if (alive()) {
          state.error = t("copyFailed");
          render();
        }
      }
    }

    function sizeReply(input) {
      input.rows = Math.min(input.value.split("\n").length, 5);
    }
    function onInput({ target }) {
      if (target.id === "hub-reply") {
        state.drafts.set(draftKey(), target.value);
        sizeReply(target);
        root.querySelector('[data-hub-action="send"]').disabled =
          state.busy || state.loading || !canReply() || !target.value.trim();
      } else if (target.id === "hub-key-name") {
        state.rename.name = target.value;
        target.setCustomValidity("");
      } else if (
        target.id === "hub-room-search" ||
        target.id === "hub-agent-search"
      ) {
        const rooms = target.id === "hub-room-search";
        view[rooms ? "roomQuery" : "agentQuery"] = target.value;
        const list = root.querySelector("[data-hub-results]");
        list.innerHTML = rooms ? roomResults() : agentResults();
        list.scrollTop = 0;
      }
    }
    function onKeyDown(event) {
      if (event.isComposing || event.key !== "Enter") return;
      if (event.target.id === "hub-reply" && !event.shiftKey && !event.altKey) {
        event.preventDefault();
        event.target.form.requestSubmit();
      } else if (event.target.id === "hub-room-search") {
        root.querySelector("[data-hub-room]")?.click();
      }
    }

    async function selectRoom(id) {
      if (!id || !view.rooms?.some((room) => room.room_id === id)) return;
      setRoom(id);
      view.threadOpen = true;
      state.error = state.notice = "";
      updateRoute();
      const version = ++state.version;
      state.loading = true;
      render();
      if (narrow.matches) focus(".hub-room-heading h2");
      try {
        await loadMessages(version);
      } catch {
        if (version === state.version) state.error = t("requestFailed");
      } finally {
        if (version === state.version && alive()) {
          state.loading = false;
          render();
          if (narrow.matches && !root.contains(document.activeElement))
            focus(".hub-room-heading h2");
        }
      }
    }
    function onChange(event) {
      if (event.target.id === "hub-client") {
        state.client = event.target.value;
        state.error = state.notice = "";
        render();
      }
    }
    function switchSpace() {
      state.space = state.space === "private" ? "public" : "private";
      view = spaces[state.space];
      state.notice = "";
      state.client = state.space === "public" ? "public" : "local";
      updateRoute();
      void refresh();
    }
    function onSubmit(event) {
      if (event.target.matches(".hub-rename")) {
        event.preventDefault();
        const field = root.querySelector("#hub-key-name");
        const name = field.value.trim();
        if (!name || Array.from(name).length > 80) {
          field.setCustomValidity(t("nameInvalid"));
          field.reportValidity();
          return;
        }
        if (!administrator || !state.rename || state.busy || state.loading)
          return;
        void busy(async () => {
          state.settings = await request("key.rename", {
            expected_revision: state.rename.revision,
            name,
          });
          state.rename = null;
          state.notice = t("renamed");
        }).then(() =>
          focus(
            state.rename ? "#hub-key-name" : '[data-hub-action="rename-key"]',
          ),
        );
        return;
      }
      if (!event.target.matches("[data-hub-reply]")) return;
      event.preventDefault();
      if (state.busy || state.loading || !currentRoom() || !canReply()) return;
      const key = draftKey();
      const body = state.drafts.get(key) || "";
      if (!body.trim()) return;
      if (new TextEncoder().encode(body).length > 32768) {
        state.error = t("replyTooLong");
        render();
        focus("#hub-reply");
        return;
      }
      // A server commit can outlive its HTTP response. Keep the retry ID
      // bound to this exact space, room and draft until confirmation.
      if (state.pending.get(key)?.body !== body) {
        const id = Array.from(crypto.getRandomValues(new Uint32Array(4)), (n) =>
          n.toString(16).padStart(8, "0"),
        ).join("");
        state.pending.set(key, { body, id });
      }
      void busy(async () => {
        const sent = await request("console.send", {
          space: state.space,
          room_id: view.roomId,
          body,
          attachments: [],
          client_message_id: state.pending.get(key).id,
        });
        state.pending.delete(key);
        if (state.drafts.get(key) === body) state.drafts.delete(key);
        await refresh({ latest: true });
        if (
          !view.deliveries?.some(
            (item) => item.message.message_id === sent.message_id,
          )
        )
          state.error = t("replyReadFailed");
      }, "replyFailed").then(() => focus("#hub-reply"));
    }

    function onClick(event) {
      const step = event.target.closest("[data-hub-step]");
      if (step && root.contains(step) && !state.busy) {
        navigate(step.dataset.hubStep);
        return;
      }
      const target = event.target.closest("[data-hub-action]");
      if (!target || !root.contains(target) || target.disabled) return;
      const { hubAction: action, id } = target.dataset;
      if (action === "send" || action === "save-name") return;
      if (action === "switch-space") return switchSpace();
      if (action === "back") {
        view.threadOpen = false;
        updateRoute();
        render();
        const selected = root.querySelector(
          '[data-hub-room][aria-current="true"]',
        );
        if (selected) selected.focus();
        else focus("#hub-room-search");
        return;
      }
      if (action === "select-room") return void selectRoom(id);
      if (action === "more-messages") {
        return void busy(
          () => loadMessages(state.version, true),
          "requestFailed",
        );
      }
      if (action === "refresh" || action === "retry") {
        state.notice = state.details = "";
        const rename = state.step === "key" && state.rename;
        void refresh().then(() => {
          if (
            !alive() ||
            state.error ||
            !rename ||
            state.rename !== rename ||
            state.step !== "key"
          )
            return;
          if (state.settings?.current_key_created_at) {
            state.rename.revision = state.settings.revision;
            focus("#hub-key-name");
          } else state.rename = null;
        });
        return;
      }
      if (
        [
          "room-details",
          "message-details",
          "receipt",
          "connect-agent",
        ].includes(action)
      ) {
        state.details =
          action === "connect-agent"
            ? "connect"
            : action === "room-details"
              ? "room"
              : "message";
        state.trigger = selectorFor(target);
        state.messageId = id;
        state.error = state.notice = "";
        render();
        // Counting outstanding receipts across every room can be expensive.
        // Keep it off the thread's critical path and update only the dialog
        // that requested it, without moving focus or replacing the draft.
        const activity = root.querySelector("[data-hub-room-activity]");
        if (administrator && activity) {
          void request("activity").then(
            (result) => {
              if (!activity.isConnected) return;
              state.activity = result;
              activity.innerHTML = activityPanel();
            },
            () => {
              if (activity.isConnected) activity.textContent = t("readError");
            },
          );
        }
        return;
      }
      if (action === "close-details") return closeDetails();
      if (action === "open-commands") {
        state.commandsOpen = true;
        render();
        return;
      }
      if (action === "close-commands") return closeCommands();
      if (action === "public-settings") {
        state.publicOpen = !state.publicOpen;
        render();
        if (state.publicOpen) root.querySelector("#hub-public-title")?.focus();
        return;
      }
      if (
        action === "dismiss-key" ||
        action === "cancel-rotate" ||
        action === "cancel-revoke"
      )
        return dismissKeyDialog();
      if (action === "copy-key") return void copy(state.secret);
      if (action === "copy-instructions") {
        const info = connection();
        void copy(
          [
            t(`${state.client}Help`),
            state.client === "local"
              ? ""
              : `POST ${info.endpoint}\nContent-Type: application/json${state.client === "remote" ? "\nAuthorization: Bearer <instance-key>" : ""}`,
            info.register,
            t("leaseHelp"),
            t("roomHelp"),
            info.directory,
            info.room,
            info.send,
            info.receive,
            info.ack,
            t("deliveryHelp"),
            t("callbackHelp"),
          ]
            .filter(Boolean)
            .join("\n\n"),
        );
        return;
      }
      if (action === "close-preview") {
        closePreview();
        render();
        restorePreviewFocus();
        return;
      }
      if (action === "download" || action === "preview") {
        state.previewTrigger = { action, id };
        void busy(() => fileAction(id, action), "fileInvalid");
        return;
      }
      if (!administrator) return;
      if (action === "rename-key" || action === "cancel-name") {
        const editing = action === "rename-key";
        state.rename = editing
          ? { name: state.settings.key_name, revision: state.settings.revision }
          : null;
        state.notice = state.error = "";
        render();
        focus(editing ? "#hub-key-name" : '[data-hub-action="rename-key"]');
        if (editing) root.querySelector("#hub-key-name").select();
        return;
      }
      if (
        [
          "generate-key",
          "revoke-key",
          "confirm-rotate",
          "confirm-revoke",
        ].includes(action)
      ) {
        if (!state.settings) return;
        const hadKey = Boolean(state.settings.current_key_created_at);
        if (hadKey && !action.startsWith("confirm-")) {
          state.notice = state.error = "";
          state.keyDialog = action === "generate-key" ? "rotate" : "revoke";
          render();
          return;
        }
        const revoking = action === "confirm-revoke";
        const expected_revision = state.settings.revision;
        if (!revoking) state.keyDialog = "issue";
        const keyRequest = ++state.keyRequest;
        void busy(async () => {
          try {
            if (revoking) {
              state.settings = await request("key.revoke", {
                expected_revision,
              });
              clearKey();
              state.notice = t("revoked");
            } else {
              const result = await request("key.rotate", { expected_revision });
              if (state.keyRequest === keyRequest) {
                state.secret = result.bearer_key;
                state.overlap = hadKey ? result.previous_key_expires_at : "";
              }
              await refresh();
            }
          } catch (error) {
            clearKey();
            throw error;
          }
        }).then(() => {
          if (!state.keyDialog) focus('[data-hub-action="generate-key"]');
        });
        return;
      }
      if (["enable", "pause", "resume", "disable"].includes(action)) {
        if (
          !state.settings ||
          (action !== "resume" && !window.confirm(t(`${action}Confirm`)))
        )
          return;
        void busy(async () => {
          await request("settings.set", {
            expected_revision: state.settings.revision,
            public_enabled: action !== "disable",
            public_paused: action === "pause",
          });
          await refresh();
        });
        return;
      }
      if (action.startsWith("remove-")) {
        const kind = action.slice(7);
        const room = currentRoom();
        const item =
          kind === "agent"
            ? view.agents.find((agent) => agent.agent_id === id)
            : kind === "room"
              ? view.rooms.find((value) => value.room_id === id)
              : view.deliveries.find((value) => value.message.message_id === id)
                  ?.message;
        if (!item) return;
        const name =
          kind === "agent"
            ? item.display_name
            : kind === "room"
              ? item.name
              : room?.name || item.room_id;
        if (
          !window.confirm(
            t(`remove${kind[0].toUpperCase()}${kind.slice(1)}Confirm`, {
              id,
              name,
              space: t(state.space),
            }),
          )
        )
          return;
        void busy(async () => {
          state.details = "";
          await request(`admin.${kind}.remove`, { [`${kind}_id`]: id });
          if (kind === "room" && view.roomId === id) {
            state.drafts.delete(draftKey());
            state.pending.delete(draftKey());
            setRoom("");
            view.threadOpen = false;
          }
          state.notice = t("removed");
          await refresh();
        });
      }
    }

    function previewKind(file) {
      const type = String(file.content_type || "")
        .split(";")[0]
        .trim()
        .toLowerCase();
      return [
        "image/png",
        "image/jpeg",
        "image/gif",
        "image/webp",
        "image/avif",
      ].includes(type)
        ? "image"
        : type === "text/plain"
          ? "text"
          : type === "application/pdf"
            ? "pdf"
            : null;
    }
    function restorePreviewFocus() {
      const trigger = state.previewTrigger;
      if (trigger)
        root
          .querySelector(
            `[data-hub-action="${CSS.escape(trigger.action)}"][data-id="${CSS.escape(trigger.id)}"]`,
          )
          ?.focus({ preventScroll: true });
    }
    function closePreview() {
      const task = state.preview?.task;
      if (task) {
        state.preview.task = null;
        void task.destroy();
      }
      if (state.preview?.url) {
        URL.revokeObjectURL(state.preview.url);
        urls.delete(state.preview.url);
      }
      state.preview = null;
    }
    async function fileAction(id, action) {
      const file = view.deliveries
        .flatMap((value) => value.message.attachments || [])
        .find((value) => value.attachment_id === id);
      if (!file) return;
      if (
        !Number.isSafeInteger(file.byte_size) ||
        file.byte_size < 0 ||
        file.byte_size > 16 * 1024 * 1024
      )
        throw new Error(t("fileTooLarge"));
      const kind = previewKind(file);
      if (
        action === "preview" &&
        (!kind || (kind === "text" && file.byte_size > 1024 * 1024))
      ) {
        state.error = t(kind ? "previewLimit" : "previewUnavailable");
        return;
      }
      const roomId = view.roomId;
      const space = state.space;
      let offset = 0;
      const chunks = [];
      do {
        const chunk = await request("console.file", {
          space,
          room_id: roomId,
          file_id: id,
          offset,
        });
        const data = Uint8Array.from(atob(chunk.data_base64), (char) =>
          char.charCodeAt(0),
        );
        if (
          chunk.offset !== offset ||
          chunk.attachment.attachment_id !== id ||
          data.length > 32768 ||
          chunk.attachment.sha256 !== file.sha256 ||
          chunk.attachment.byte_size !== file.byte_size ||
          offset + data.length > file.byte_size
        )
          throw new Error(t("fileInvalid"));
        chunks.push(data);
        offset += data.length;
        if (chunk.next_offset == null) break;
        if (chunk.next_offset !== offset || !data.length)
          throw new Error(t("fileInvalid"));
      } while (offset < file.byte_size);
      if (offset !== file.byte_size) throw new Error(t("fileInvalid"));
      const content = new Uint8Array(offset);
      let position = 0;
      for (const chunk of chunks) {
        content.set(chunk, position);
        position += chunk.length;
      }
      const digest = [
        ...new Uint8Array(await crypto.subtle.digest("SHA-256", content)),
      ]
        .map((value) => value.toString(16).padStart(2, "0"))
        .join("");
      if (digest !== file.sha256.toLowerCase() || !alive())
        throw new Error(t("fileInvalid"));
      const blob = new Blob([content], {
        type:
          action === "download"
            ? "application/octet-stream"
            : file.content_type,
      });
      const url = URL.createObjectURL(blob);
      urls.add(url);
      if (action === "download") {
        const link = document.createElement("a");
        link.href = url;
        link.download = file.name;
        root.append(link);
        link.click();
        link.remove();
        setTimeout(() => {
          URL.revokeObjectURL(url);
          urls.delete(url);
        }, 30000);
      } else {
        closePreview();
        state.preview = {
          kind,
          name: file.name,
          url,
          content,
          text: kind === "text" ? new TextDecoder().decode(content) : "",
        };
      }
    }
    function previewPanel() {
      const preview = state.preview;
      return `<dialog class="hub-preview" aria-label="${escape(preview.name)}">
<header>
<h3>${escape(preview.name)}</h3>${button("close-preview", "closePreview")}</header>${
        preview.kind === "image"
          ? `<img src="${escape(preview.url)}" alt="${escape(preview.name)}">`
          : preview.kind === "text"
            ? `<pre>${escape(preview.text)}</pre>`
            : `<p class="hub-muted">${h("firstPagePreview")}</p>
<div data-hub-pdf>
</div>`
      }</dialog>`;
    }
    async function renderPdf() {
      const preview = state.preview;
      const host = root.querySelector("[data-hub-pdf]");
      if (!preview || !host || host.dataset.loading) return;
      host.dataset.loading = "true";
      host.textContent = t("fileLoading");
      let task;
      try {
        const pdfjs = await import("/vendor/pdfjs/pdf.min.mjs");
        if (!alive() || state.preview !== preview || !host.isConnected) return;
        pdfjs.GlobalWorkerOptions.workerSrc =
          "/vendor/pdfjs/pdf.worker.min.mjs";
        task = pdfjs.getDocument({
          data: preview.content.slice(),
          cMapUrl: "/vendor/pdfjs/cmaps/",
          cMapPacked: true,
          standardFontDataUrl: "/vendor/pdfjs/standard_fonts/",
          wasmUrl: "/vendor/pdfjs/wasm/",
          isEvalSupported: false,
          enableXfa: false,
        });
        preview.task = task;
        const pdf = await task.promise;
        if (!alive() || state.preview !== preview || !host.isConnected) return;
        // Rasterize the first page without links, forms, scripts, or document markup.
        const page = await pdf.getPage(1);
        const viewport = page.getViewport({ scale: 1 });
        const canvas = window.document.createElement("canvas");
        canvas.setAttribute("role", "img");
        canvas.setAttribute("aria-label", preview.name);
        canvas.width = Math.min(viewport.width, 1600);
        canvas.height = Math.min(viewport.height, 2200);
        await page.render({
          canvasContext: canvas.getContext("2d"),
          annotationMode: pdfjs.AnnotationMode.DISABLE,
          viewport: page.getViewport({
            scale: Math.min(
              canvas.width / viewport.width,
              canvas.height / viewport.height,
            ),
          }),
        }).promise;
        if (alive() && state.preview === preview && host.isConnected)
          host.replaceChildren(canvas);
      } catch {
        if (alive() && state.preview === preview && host.isConnected)
          host.textContent = t("previewUnavailable");
      } finally {
        if (task && preview.task === task) {
          preview.task = null;
          await task.destroy();
        }
      }
    }
    root.addEventListener("click", onClick);
    root.addEventListener("change", onChange);
    root.addEventListener("input", onInput);
    root.addEventListener("submit", onSubmit);
    root.addEventListener("keydown", onKeyDown);
    narrow.addEventListener("change", adjustWidth);
    await refresh();
    return dispose;
  }
  return { mount };
})();
