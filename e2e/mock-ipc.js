// 浏览器内模拟 Tauri 后端（与 src-tauri/src/commands.rs 行为对齐），供 Playwright 在 WebKit 中测试前端。
(() => {
  const db = { groups: [], connections: [], secrets: {} };
  let n = 0;
  const id = () => `id-${++n}`;
  const err = (code, message) => Promise.reject({ code, message });
  const withSecrets = (c) => ({ ...c, savedSecrets: Object.keys(db.secrets[c.id] || {}) });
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
    "plugin:path|resolve_directory": () => "/Users/test",
    "plugin:path|join": ({ paths }) => paths.join("/").replace(/\/+/g, "/"),
    "plugin:dialog|open": () => "/Users/test/.ssh/id_ed25519",
  };
  window.__QIMEN_MOCK__ = db;
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
    transformCallback: () => 0,
    invoke: async (cmd, args) => {
      const h = handlers[cmd];
      if (!h) return err("internal", `mock 未实现命令 ${cmd}`);
      return h(args || {});
    },
  };
})();
