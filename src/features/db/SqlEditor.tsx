import { autocompletion } from "@codemirror/autocomplete";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { MySQL, PostgreSQL, SQLite, StandardSQL, sql, type SQLConfig, type SQLDialect } from "@codemirror/lang-sql";
import { Compartment, EditorState, type Extension } from "@codemirror/state";
import { EditorView, keymap, lineNumbers, highlightActiveLine, drawSelection, placeholder as cmPlaceholder } from "@codemirror/view";
import { bracketMatching, defaultHighlightStyle, syntaxHighlighting } from "@codemirror/language";
import { searchKeymap, highlightSelectionMatches } from "@codemirror/search";
import { useEffect, useImperativeHandle, useRef, forwardRef } from "react";

import type { ConnectionKind } from "../../lib/ipc";

export interface SqlEditorHandle {
  getValue: () => string;
  setValue: (v: string) => void;
  /** 选中文本；没有选中则返回光标所在的语句 */
  getRunnable: () => string;
  focus: () => void;
}

export interface SqlSchemaHint {
  /** 表名 → 字段名列表（空数组表示只知道表名） */
  tables: Record<string, string[]>;
  defaultSchema?: string;
}

function dialectFor(kind: ConnectionKind): SQLDialect {
  switch (kind) {
    case "mysql":
      return MySQL;
    case "postgres":
    case "kingbase":
      return PostgreSQL;
    case "sqlite":
      return SQLite;
    default:
      return StandardSQL;
  }
}

/** 找光标所在的语句（按字符串外的分号切分） */
export function statementAt(text: string, pos: number): string {
  let quote: string | null = null;
  let start = 0;
  let lineComment = false;
  let blockComment = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (lineComment) {
      if (ch === "\n") lineComment = false;
      continue;
    }
    if (blockComment) {
      if (ch === "*" && text[i + 1] === "/") {
        blockComment = false;
        i++;
      }
      continue;
    }
    if (quote) {
      if (ch === "\\" && quote !== "`") i++;
      else if (ch === quote) quote = null;
      continue;
    }
    if (ch === "'" || ch === '"' || ch === "`") quote = ch;
    else if (ch === "-" && text[i + 1] === "-") lineComment = true;
    else if (ch === "#") lineComment = true;
    else if (ch === "/" && text[i + 1] === "*") blockComment = true;
    else if (ch === ";") {
      if (pos <= i) return text.slice(start, i).trim();
      start = i + 1;
    }
  }
  return text.slice(start).trim();
}

export const SqlEditor = forwardRef<
  SqlEditorHandle,
  {
    kind: ConnectionKind;
    initial?: string;
    schema?: SqlSchemaHint;
    onRun: (sql: string) => void;
    onChange?: (v: string) => void;
    placeholder?: string;
  }
>(function SqlEditor({ kind, initial = "", schema, onRun, onChange, placeholder }, ref) {
  const host = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const langCompartment = useRef(new Compartment());
  const runRef = useRef(onRun);
  const changeRef = useRef(onChange);
  runRef.current = onRun;
  changeRef.current = onChange;

  const buildSql = (hint?: SqlSchemaHint): Extension => {
    const cfg: SQLConfig = { dialect: dialectFor(kind), upperCaseKeywords: true };
    if (hint) {
      cfg.schema = hint.tables;
      cfg.defaultSchema = hint.defaultSchema;
    }
    return sql(cfg);
  };

  useEffect(() => {
    if (!host.current) return;
    const run = (v: EditorView, all: boolean) => {
      const sel = v.state.selection.main;
      const text = v.state.doc.toString();
      const target = all ? text : sel.empty ? statementAt(text, sel.head) : v.state.sliceDoc(sel.from, sel.to);
      if (target.trim()) runRef.current(target);
      return true;
    };
    const state = EditorState.create({
      doc: initial,
      extensions: [
        lineNumbers(),
        history(),
        drawSelection(),
        highlightActiveLine(),
        bracketMatching(),
        highlightSelectionMatches(),
        syntaxHighlighting(defaultHighlightStyle, { fallback: true }),
        autocompletion(),
        langCompartment.current.of(buildSql(schema)),
        keymap.of([
          { key: "Mod-Enter", run: (v) => run(v, false) },
          { key: "Mod-Shift-Enter", run: (v) => run(v, true) },
          indentWithTab,
          ...defaultKeymap,
          ...historyKeymap,
          ...searchKeymap,
        ]),
        EditorView.updateListener.of((u) => {
          if (u.docChanged) changeRef.current?.(u.state.doc.toString());
        }),
        cmPlaceholder(placeholder ?? "输入 SQL，⌘↵ 执行当前语句 / 选中，⌘⇧↵ 执行全部"),
        EditorView.theme({
          "&": { height: "100%", fontSize: "12.5px" },
          ".cm-scroller": { fontFamily: "ui-monospace, Menlo, 'SF Mono', Consolas, monospace", lineHeight: "1.5" },
          ".cm-content": { padding: "6px 0" },
          "&.cm-focused": { outline: "none" },
          ".cm-gutters": { background: "transparent", borderRight: "1px solid var(--color-line, #e5e7eb)" },
        }),
      ],
    });
    const v = new EditorView({ state, parent: host.current });
    view.current = v;
    return () => {
      v.destroy();
      view.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [kind]);

  // 元数据更新时只重配语言（保留编辑内容和撤销历史）
  useEffect(() => {
    const v = view.current;
    if (!v) return;
    v.dispatch({ effects: langCompartment.current.reconfigure(buildSql(schema)) });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [schema]);

  useImperativeHandle(ref, () => ({
    getValue: () => view.current?.state.doc.toString() ?? "",
    setValue: (text) => {
      const v = view.current;
      if (!v) return;
      v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: text } });
    },
    getRunnable: () => {
      const v = view.current;
      if (!v) return "";
      const sel = v.state.selection.main;
      const text = v.state.doc.toString();
      return sel.empty ? statementAt(text, sel.head) : v.state.sliceDoc(sel.from, sel.to);
    },
    focus: () => view.current?.focus(),
  }));

  return <div ref={host} className="h-full min-h-0 overflow-hidden" data-sql-editor />;
});
