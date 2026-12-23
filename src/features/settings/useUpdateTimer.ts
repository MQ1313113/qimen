// 后台自动检查更新：启动 30 秒后看一次，之后每 6 小时看一次；距上次检查不到一天的不查。
// 只检查，不下载不安装——查到了底栏有个「新版本」的提示，用户点进设置自己决定。
import { useEffect } from "react";

import { LAST_KEY, useUpdate } from "../../stores/update";

const FIRST_MS = 30_000;
const EVERY_MS = 6 * 3600_000;
const DAY_MS = 24 * 3600_000;

export function useUpdateTimer() {
  useEffect(() => {
    const tick = () => {
      const st = useUpdate.getState();
      if (!st.autoCheck) return;
      const last = Number(localStorage.getItem(LAST_KEY) ?? 0);
      if (Date.now() - last < DAY_MS) return;
      void st.check(true);
    };
    const first = setTimeout(tick, FIRST_MS);
    const every = setInterval(tick, EVERY_MS);
    return () => {
      clearTimeout(first);
      clearInterval(every);
    };
  }, []);
}
