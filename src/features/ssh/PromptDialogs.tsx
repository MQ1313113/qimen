import { ShieldAlert, ShieldQuestion } from "lucide-react";
import { createContext, useContext, useEffect, useRef, useState } from "react";

import { Button, Checkbox, Field, Modal, TextInput } from "../../components/ui";
import type { Answer, PromptEvent } from "../../lib/ipc";
import { usePrompts } from "../../stores/prompts";

/** 这个提问是谁发起的（不是当前正看着的东西发起的时候要说明，比如后台在执行的部署命令） */
const PromptOrigin = createContext<string | null>(null);

/** 这个会话里问到的密码存不存得下来。快速连接（没有保存成连接）的没地方存：不给「记住」那个勾，免得勾了也白勾 */
const CanRemember = createContext(true);

function OriginLine() {
  const text = useContext(PromptOrigin);
  if (!text) return null;
  return (
    <div className="mb-2 rounded bg-panel px-2 py-1 text-[11px] leading-relaxed text-muted" data-prompt-origin>
      {text}
    </div>
  );
}

/**
 * 显示属于某个标签（会话 ID 以 tabId: 开头）的第一个待回答提问。标签不可见时不显示。
 * context：对话框顶上多一行说明是谁在问
 */
export function PromptHost({ sessionPrefix, visible, context, canRemember = true }: { sessionPrefix: string; visible: boolean; context?: string; canRemember?: boolean }) {
  const current = usePrompts((s) => s.queue.find((p) => p.sessionId.startsWith(sessionPrefix)));
  const answer = usePrompts((s) => s.answer);
  if (!current || !visible) return null;
  // key 保证切换到下一个提问时表单状态重置
  return (
    <PromptOrigin.Provider value={context ?? null}>
      <CanRemember.Provider value={canRemember}>
        <PromptDialog key={current.id} event={current} onAnswer={(a) => answer(current.id, a)} />
      </CanRemember.Provider>
    </PromptOrigin.Provider>
  );
}

function PromptDialog({ event, onAnswer }: { event: PromptEvent; onAnswer: (a: Answer) => void }) {
  const p = event.prompt;
  const cancel = () => onAnswer({ type: "cancel" });
  switch (p.type) {
    case "hostKey":
      return <HostKeyDialog prompt={p} onAnswer={onAnswer} />;
    case "password":
      return (
        <SecretDialog
          title={p.retry ? "密码错误，请重新输入" : "输入密码"}
          subtitle={`${p.username}@${p.host}`}
          label="密码"
          rememberLabel="记住密码（加密保存）"
          error={p.retry}
          onCancel={cancel}
          onSubmit={(value, remember) => onAnswer({ type: "text", value, remember })}
        />
      );
    case "passphrase":
      return (
        <SecretDialog
          title={p.retry ? "口令错误，请重新输入" : "私钥已加密，请输入口令"}
          subtitle={p.keyPath}
          label="私钥口令"
          rememberLabel="记住口令（加密保存）"
          error={p.retry}
          onCancel={cancel}
          onSubmit={(value, remember) => onAnswer({ type: "text", value, remember })}
        />
      );
    case "sudo":
      // 部署：登录的账号不是 root，它的 sudo 要密码。密码只在这次运行期间留在内存里，不保存
      return (
        <SecretDialog
          title={p.retry ? "sudo 密码不对，请重新输入" : "需要 sudo 密码"}
          subtitle={`${p.username}@${p.host} 不是 root 账号，在这台服务器上做改动要经过 sudo，而它的 sudo 需要密码（通常就是这个账号的登录密码）。`}
          label="sudo 密码"
          rememberLabel="Qimen 退出之前记住（只放在内存里，不保存）"
          submitText="确定"
          error={p.retry}
          onCancel={cancel}
          onSubmit={(value, remember) => onAnswer({ type: "text", value, remember })}
        />
      );
    case "keyboardInteractive":
      return <InteractiveDialog prompt={p} onAnswer={onAnswer} />;
    case "zmodemReceive":
      return <ZmodemPicker key={event.id} mode="receive" fileName={p.fileName} size={p.size} defaultDir={p.defaultDir} onAnswer={onAnswer} />;
    case "zmodemSend":
      return <ZmodemPicker key={event.id} mode="send" onAnswer={onAnswer} />;
  }
}

/** 服务器执行了 sz / rz：直接弹系统文件框选择保存目录 / 要发送的文件 */
function ZmodemPicker(props: {
  mode: "receive" | "send";
  fileName?: string;
  size?: number;
  defaultDir?: string;
  onAnswer: (a: Answer) => void;
}) {
  const { mode, fileName, size, defaultDir, onAnswer } = props;
  const asked = useRef(false);
  useEffect(() => {
    if (asked.current) return;
    asked.current = true;
    (async () => {
      const { open } = await import("@tauri-apps/plugin-dialog");
      if (mode === "receive") {
        const dir = await open({ directory: true, multiple: false, defaultPath: defaultDir, title: `保存 ${fileName ?? ""} 到…` }).catch(() => null);
        onAnswer(typeof dir === "string" ? { type: "text", value: dir, remember: false } : { type: "cancel" });
      } else {
        const files = await open({ directory: false, multiple: true, title: "选择要发送到服务器的文件" }).catch(() => null);
        const list = Array.isArray(files) ? files : files ? [files] : [];
        onAnswer(list.length ? { type: "texts", values: list } : { type: "cancel" });
      }
    })();
  }, [mode, fileName, defaultDir, onAnswer]);
  return (
    <Modal open onOpenChange={() => {}} restoreFocus={false} title={mode === "receive" ? "服务器正在发送文件（sz）" : "服务器正在等待接收文件（rz）"} width={400}>
      <div className="text-[12px] leading-relaxed">
        {mode === "receive" ? (
          <>
            {fileName}（{formatBytes(size ?? 0)}）<br />
            请在弹出的窗口中选择保存位置。取消则中止传输。
          </>
        ) : (
          <>请在弹出的窗口中选择要发送的文件（可多选）。取消则中止传输。</>
        )}
      </div>
    </Modal>
  );
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

function HostKeyDialog({
  prompt: p,
  onAnswer,
}: {
  prompt: Extract<PromptEvent["prompt"], { type: "hostKey" }>;
  onAnswer: (a: Answer) => void;
}) {
  const changed = p.status === "changed";
  const hostLabel = p.port === 22 ? p.host : `${p.host}:${p.port}`;
  return (
    <Modal
      open
      restoreFocus={false}
      onOpenChange={(o) => !o && onAnswer({ type: "cancel" })}
      title={changed ? "警告：服务器指纹已变化" : "首次连接，请确认服务器指纹"}
      width={520}
      footer={
        changed ? (
          <>
            <Button variant="primary" onClick={() => onAnswer({ type: "cancel" })}>
              断开（推荐）
            </Button>
            <Button variant="danger" onClick={() => onAnswer({ type: "accept", save: true })}>
              我确认服务器已重装，更新指纹
            </Button>
          </>
        ) : (
          <>
            <Button onClick={() => onAnswer({ type: "cancel" })}>取消</Button>
            <Button onClick={() => onAnswer({ type: "accept", save: false })}>仅本次接受</Button>
            <Button variant="primary" onClick={() => onAnswer({ type: "accept", save: true })}>
              接受并保存
            </Button>
          </>
        )
      }
    >
      <OriginLine />
      <div className="flex gap-3 text-[12px] leading-relaxed">
        {changed ? (
          <ShieldAlert className="mt-0.5 shrink-0 text-danger" size={28} />
        ) : (
          <ShieldQuestion className="mt-0.5 shrink-0 text-accent" size={28} />
        )}
        <div className="min-w-0 flex-1">
          {changed ? (
            <p className="mb-2 text-danger">
              {hostLabel} 的主机密钥与上次保存的不一致。可能是服务器重装了系统，也可能有人正在拦截你的连接（中间人攻击）。
              如果不确定，请先联系服务器管理员核对指纹。
            </p>
          ) : (
            <p className="mb-2">
              这是第一次连接 {hostLabel}。如果你能向管理员核对指纹，请确认一致后再接受。
            </p>
          )}
          <table className="selectable w-full">
            <tbody>
              <tr>
                <td className="w-16 py-0.5 align-top text-muted">类型</td>
                <td className="py-0.5 font-mono">{p.algorithm}</td>
              </tr>
              <tr>
                <td className="py-0.5 align-top text-muted">{changed ? "新指纹" : "指纹"}</td>
                <td className="py-0.5 font-mono break-all">{p.fingerprint}</td>
              </tr>
              {changed && p.oldFingerprint && (
                <tr>
                  <td className="py-0.5 align-top text-muted">原指纹</td>
                  <td className="py-0.5 font-mono break-all">{p.oldFingerprint}</td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </div>
    </Modal>
  );
}

function SecretDialog(props: {
  title: string;
  subtitle: string;
  label: string;
  rememberLabel: string;
  /** 提交按钮上的字（默认「登录」） */
  submitText?: string;
  error: boolean;
  onCancel: () => void;
  onSubmit: (value: string, remember: boolean) => void;
}) {
  const [value, setValue] = useState("");
  const [remember, setRemember] = useState(false);
  const canRemember = useContext(CanRemember);
  return (
    <Modal
      open
      restoreFocus={false}
      onOpenChange={(o) => !o && props.onCancel()}
      title={props.title}
      width={420}
      footer={
        <>
          <Button onClick={props.onCancel}>取消</Button>
          <Button variant="primary" type="submit" form="secret-form">
            {props.submitText ?? "登录"}
          </Button>
        </>
      }
    >
      <form
        id="secret-form"
        onSubmit={(e) => {
          e.preventDefault();
          props.onSubmit(value, remember);
        }}
      >
        <OriginLine />
        <div className={`mb-3 text-[12px] break-all ${props.error ? "text-danger" : "text-muted"}`}>{props.subtitle}</div>
        <Field label={props.label}>
          <TextInput type="password" autoFocus autoComplete="off" value={value} onChange={(e) => setValue(e.target.value)} />
          {canRemember ? (
            <Checkbox label={props.rememberLabel} checked={remember} onChange={setRemember} />
          ) : (
            <span className="text-[11px] text-muted" data-no-remember>
              这是快速连接，密码没地方存。想让 Qimen 记住它：连上之后点终端上方的「保存为连接」
            </span>
          )}
        </Field>
      </form>
    </Modal>
  );
}

function InteractiveDialog({
  prompt: p,
  onAnswer,
}: {
  prompt: Extract<PromptEvent["prompt"], { type: "keyboardInteractive" }>;
  onAnswer: (a: Answer) => void;
}) {
  const [values, setValues] = useState<string[]>(() => p.prompts.map(() => ""));
  return (
    <Modal
      open
      restoreFocus={false}
      onOpenChange={(o) => !o && onAnswer({ type: "cancel" })}
      title={p.name || "服务器要求验证"}
      width={440}
      footer={
        <>
          <Button onClick={() => onAnswer({ type: "cancel" })}>取消</Button>
          <Button variant="primary" type="submit" form="ki-form">
            提交
          </Button>
        </>
      }
    >
      <form
        id="ki-form"
        onSubmit={(e) => {
          e.preventDefault();
          onAnswer({ type: "texts", values });
        }}
      >
        <OriginLine />
        <div className="mb-3 text-[12px] text-muted">
          {p.username}@{p.host}
        </div>
        {p.instructions && <div className="selectable mb-3 text-[12px] whitespace-pre-wrap">{p.instructions}</div>}
        {p.prompts.map((q, i) => (
          <Field key={i} label={q.text.replace(/[:：]\s*$/, "") || "输入"}>
            <TextInput
              autoFocus={i === 0}
              type={q.echo ? "text" : "password"}
              autoComplete="off"
              value={values[i]}
              onChange={(e) => setValues((v) => v.map((x, j) => (j === i ? e.target.value : x)))}
            />
          </Field>
        ))}
      </form>
    </Modal>
  );
}
