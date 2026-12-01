// 浏览器内模拟 Tauri 后端（与 src-tauri/src/commands.rs、ssh/manager.rs 行为对齐），供 Playwright 在 WebKit 中测试前端。
(() => {
  const db = { groups: [], connections: [], secrets: {}, sshWrites: [], answers: [], closed: [] };
  let n = 0;
  const id = () => `id-${++n}`;
  const err = (code, message) => Promise.reject({ code, message });
  const withSecrets = (c) => ({ ...c, savedSecrets: Object.keys(db.secrets[c.id] || {}) });

  // ---- 回调 / 事件 / Channel ----
  const callbacks = new Map();
  let cbSeq = 1;
  const listeners = new Map(); // event -> Set<callbackId>
  const emit = (event, payload) => {
    for (const cb of listeners.get(event) ?? []) callbacks.get(cb)?.({ event, id: 0, payload });
  };
  /** 向前端 Channel 推送一条消息（按 Tauri 的 { index, message } 协议） */
  const channelIndex = new Map();
  const pushChannel = (channelRef, message) => {
    const cid = Number(String(channelRef).replace("__CHANNEL__:", ""));
    const index = channelIndex.get(cid) ?? 0;
    channelIndex.set(cid, index + 1);
    callbacks.get(cid)?.({ index, message });
  };
  const bytes = (s) => new TextEncoder().encode(s).buffer;

  /** 每个 SSH 会话：{ output, promptIds } */
  const sessions = new Map();
  const pendingPrompts = new Map(); // promptId -> resolve
  let promptSeq = 0;
  const ask = (sessionId, prompt) =>
    new Promise((resolve) => {
      const pid = `p-${++promptSeq}`;
      pendingPrompts.set(pid, resolve);
      emit("ssh://prompt", { id: pid, sessionId, prompt });
    });

  /** 模拟连接流程：首次连接确认指纹；host 含 "pw" 时询问密码；host 含 "fail" 时连接失败 */
  const knownHosts = new Set();
  async function runSession(sessionId, target, output) {
    const host = target.type === "adhoc" ? target.host : db.connections.find((c) => c.id === target.connId)?.host;
    const ev = (e) => emit(`ssh://session/${sessionId}`, e);
    await new Promise((r) => setTimeout(r, 30));
    ev({ type: "progress", message: `正在连接 ${host}:22 …` });
    if (host.includes("fail")) {
      ev({ type: "closed", reason: "failed", message: "连接被拒绝（端口未开放或被防火墙拦截）" });
      return;
    }
    if (!knownHosts.has(host)) {
      const a = await ask(sessionId, {
        type: "hostKey",
        host,
        port: 22,
        algorithm: "ssh-ed25519",
        fingerprint: "SHA256:mockmockmockmockmockmockmockmockmockmockmo",
        status: "unknown",
        oldFingerprint: null,
      });
      db.answers.push(a);
      if (a.type !== "accept") {
        ev({ type: "closed", reason: "failed", message: "已拒绝服务器的主机指纹，连接已中止" });
        return;
      }
      if (a.save) knownHosts.add(host);
    }
    if (host.includes("pw")) {
      const a = await ask(sessionId, { type: "password", host, username: "root", retry: false });
      db.answers.push(a);
      if (a.type !== "text") {
        ev({ type: "closed", reason: "failed", message: "已取消" });
        return;
      }
    }
    sessions.set(sessionId, { output });
    const conn = target.type === "saved" ? db.connections.find((c) => c.id === target.connId) : null;
    const fw = conn?.options?.forwards ?? [];
    if (fw.length)
      ev({
        type: "forwards",
        items: fw.map((f, i) => ({
          label: `${f.bindHost}:${f.bindPort} → ${f.remoteHost}:${f.remotePort}`,
          localPort: i === 0 ? f.bindPort || 50000 + i : null,
          error: i === 0 ? null : `本地端口 ${f.bindHost}:${f.bindPort} 已被占用`,
        })),
      });
    ev({ type: "connected", route: host, banner: null });
    pushChannel(output, bytes(`Welcome to ${host}\r\n\x1b[32mroot@${host}\x1b[0m:~# `));
  }

  const handlers = {
    list_tree: () => ({ groups: db.groups, connections: db.connections.map(withSecrets) }),
    create_group: ({ name, parentId }) => {
      const g = { id: id(), parentId: parentId ?? null, name, sort: db.groups.length };
      db.groups.push(g);
      return g;
    },
    rename_group: ({ id, name }) => void (db.groups.find((g) => g.id === id).name = name),
    move_group: ({ id, parentId }) => void (db.groups.find((g) => g.id === id).parentId = parentId),
    delete_group: ({ id }) => {
      const g = db.groups.find((g) => g.id === id);
      db.connections.forEach((c) => c.groupId === id && (c.groupId = g.parentId));
      db.groups.forEach((x) => x.parentId === id && (x.parentId = g.parentId));
      db.groups = db.groups.filter((x) => x.id !== id);
    },
    create_connection: ({ input }) => {
      if (!input.name.trim()) return err("invalid", "参数无效：连接名称不能为空");
      const now = Date.now();
      const c = { ...input, id: id(), sort: db.connections.length, createdAt: now, updatedAt: now };
      db.connections.push(c);
      return withSecrets(c);
    },
    update_connection: ({ id, input }) => {
      const c = db.connections.find((c) => c.id === id);
      Object.assign(c, input, { updatedAt: Date.now() });
      return withSecrets(c);
    },
    move_connection: ({ id, groupId }) => void (db.connections.find((c) => c.id === id).groupId = groupId),
    delete_connection: ({ id }) => {
      db.connections = db.connections.filter((c) => c.id !== id);
      db.connections.forEach((c) => c.tunnelId === id && (c.tunnelId = null));
      delete db.secrets[id];
    },
    set_secret: ({ connId, field, value }) => {
      db.secrets[connId] ??= {};
      if (value === null) delete db.secrets[connId][field];
      else db.secrets[connId][field] = value;
    },

    // ---- SSH ----
    ssh_open: ({ sessionId, target, output }) => {
      runSession(sessionId, target, output);
    },
    ssh_write: ({ sessionId, data }) => {
      db.sshWrites.push(data);
      const s = sessions.get(sessionId);
      if (!s) return err("not_found", "会话不存在");
      // 回显；回车时模拟执行
      if (data === "\r") {
        const line = db.sshWrites.slice(0, -1).join("").split("\r").pop();
        let out = "\r\n";
        if (line === "exit") {
          pushChannel(s.output, bytes("\r\nlogout\r\n"));
          sessions.delete(sessionId);
          emit(`ssh://session/${sessionId}`, { type: "closed", reason: "exited", message: "会话已结束" });
          return;
        }
        if (line.startsWith("echo ")) out += line.slice(5) + "\r\n";
        pushChannel(s.output, bytes(out + "root:~# "));
      } else {
        pushChannel(s.output, bytes(data));
      }
    },
    ssh_resize: () => {},
    ssh_ack: () => {},
    ssh_close: ({ sessionId }) => {
      db.closed.push(sessionId);
      sessions.delete(sessionId);
    },
    ssh_answer: ({ promptId, answer }) => {
      const r = pendingPrompts.get(promptId);
      pendingPrompts.delete(promptId);
      r?.(answer);
      return !!r;
    },

    // ---- 插件 ----
    "plugin:path|resolve_directory": () => "/Users/test",
    "plugin:path|join": ({ paths }) => paths.join("/").replace(/\/+/g, "/"),
    "plugin:dialog|open": () => "/Users/test/.ssh/id_ed25519",
    "plugin:event|listen": ({ event, handler }) => {
      if (!listeners.has(event)) listeners.set(event, new Set());
      listeners.get(event).add(handler);
      return handler;
    },
    "plugin:event|unlisten": ({ event, eventId }) => void listeners.get(event)?.delete(eventId),
    "plugin:clipboard-manager|read_text": () => db.clipboard ?? "",
    "plugin:clipboard-manager|write_text": ({ text }) => void (db.clipboard = text),
  };
  window.__QIMEN_MOCK__ = db;
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
    transformCallback: (cb) => {
      const cid = cbSeq++;
      callbacks.set(cid, cb);
      return cid;
    },
    unregisterCallback: (cid) => callbacks.delete(cid),
    invoke: async (cmd, args) => {
      const h = handlers[cmd];
      if (!h) return err("internal", `mock 未实现命令 ${cmd}`);
      // Channel 参数按 Tauri 的序列化方式转成 "__CHANNEL__:id"
      const a = { ...(args || {}) };
      for (const [k, v] of Object.entries(a)) if (v && typeof v === "object" && "toJSON" in v && v.id) a[k] = v.toJSON();
      return h(a);
    },
  };
})();
