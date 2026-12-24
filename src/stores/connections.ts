import { create } from "zustand";

import { api, errorMessage, type Connection, type ConnectionInput, type Group, type SecretField } from "../lib/ipc";

/** 表单里对敏感字段的操作：undefined 不变，null 清除，字符串 保存新值 */
export type SecretChanges = Partial<Record<SecretField, string | null>>;

interface ConnectionsState {
  groups: Group[];
  connections: Connection[];
  loaded: boolean;
  error: string | null;
  /** 最近一次操作失败的提示（状态栏显示） */
  toast: string | null;

  load: () => Promise<void>;
  createGroup: (name: string, parentId: string | null) => Promise<void>;
  renameGroup: (id: string, name: string) => Promise<void>;
  deleteGroup: (id: string) => Promise<void>;
  saveConnection: (id: string | null, input: ConnectionInput, secrets: SecretChanges) => Promise<Connection>;
  moveConnection: (id: string, groupId: string | null) => Promise<void>;
  moveGroup: (id: string, parentId: string | null) => Promise<void>;
  deleteConnection: (id: string) => Promise<void>;
  /** 撤销删除：把刚删掉的连接放回去（连同密码和收藏） */
  undoDeleteConnection: (id: string) => Promise<void>;
  setToast: (msg: string | null) => void;
}

export const useConnections = create<ConnectionsState>((set, get) => {
  /** 执行写操作后重新加载整棵树；失败时显示提示并继续抛出，便于对话框保持打开 */
  async function mutate<T>(op: () => Promise<T>): Promise<T> {
    try {
      const r = await op();
      await get().load();
      return r;
    } catch (e) {
      set({ toast: errorMessage(e) });
      // 做到一半失败的（连接建好了、密码没存上）：树里已经多了东西，照样刷新
      void get().load();
      throw e;
    }
  }

  return {
    groups: [],
    connections: [],
    loaded: false,
    error: null,
    toast: null,

    load: async () => {
      try {
        const t = await api.listTree();
        set({ groups: t.groups, connections: t.connections, loaded: true, error: null });
      } catch (e) {
        set({ error: errorMessage(e), loaded: true });
      }
    },

    createGroup: (name, parentId) => mutate(() => api.createGroup(name, parentId)).then(() => undefined),
    renameGroup: (id, name) => mutate(() => api.renameGroup(id, name)),
    deleteGroup: (id) => mutate(() => api.deleteGroup(id)),

    saveConnection: (id, input, secrets) =>
      mutate(async () => {
        const conn = id ? await api.updateConnection(id, input) : await api.createConnection(input);
        try {
          for (const [field, value] of Object.entries(secrets) as [SecretField, string | null | undefined][]) {
            if (value !== undefined) await api.setSecret(conn.id, field, value);
          }
        } catch (e) {
          // 连接本身已经建好 / 改好了，是密码没存上（比如系统钥匙串没授权）：把连接带在错误里。
          // 对话框要靠它知道「已经建过了」——不然再点一次保存，就又建出一条一样的
          throw { code: (e as { code?: string })?.code ?? "internal", message: errorMessage(e), saved: conn };
        }
        return conn;
      }),

    moveConnection: (id, groupId) => mutate(() => api.moveConnection(id, groupId)),
    moveGroup: (id, parentId) => mutate(() => api.moveGroup(id, parentId)),
    deleteConnection: (id) => mutate(() => api.deleteConnection(id)),
    undoDeleteConnection: (id) => mutate(() => api.undoDeleteConnection(id)),
    setToast: (toast) => set({ toast }),
  };
});
