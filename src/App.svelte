<script lang="ts">
  import TitleBar from "./components/TitleBar.svelte";
  import BackgroundLayer from "./components/BackgroundLayer.svelte";
  import Sidebar from "./components/Sidebar.svelte";
  import Toasts from "./components/Toasts.svelte";
  import TaskDock from "./components/TaskDock.svelte";
  import LogViewer from "./components/LogViewer.svelte";
  import CrashDialog from "./components/CrashDialog.svelte";
  import Launch from "./pages/Launch.svelte";
  import Instances from "./pages/Instances.svelte";
  import Mods from "./pages/Mods.svelte";
  import Multiplayer from "./pages/Multiplayer.svelte";
  import Accounts from "./pages/Accounts.svelte";
  import Settings from "./pages/Settings.svelte";
  import ModpackInstall from "./components/ModpackInstall.svelte";
  import UpdateDialog from "./components/UpdateDialog.svelte";
  import { checkUpdate } from "./lib/update.svelte";
  import { getCurrentWebview } from "@tauri-apps/api/webview";
  import type { ModpackInfo, PackSource } from "./lib/api";
  import { app, init, showError } from "./lib/state.svelte";
  import { background } from "./lib/background-state.svelte";
  import { textOnBackground, glassOnBackground } from "./lib/background";
  import { api } from "./lib/api";
  import { page } from "./lib/motion";
  import { tick } from "svelte";

  let ready = $state(false);
  // 有任务面板时给页面底部留出空间，避免遮住内容
  const dockPad = $derived.by(() => {
    const n = app.tasks.filter((t) => t.state === "running" || t.state === "failed").length;
    // 任务折叠在右下角的悬浮按钮里，只需给按钮留出位置
    return n && app.page !== "launch" ? "88px" : undefined;
  });
  // 把整合包文件拖进窗口即可导入
  let dragging = $state(false);
  let dropOpen = $state(false);
  let dropSource = $state<PackSource | null>(null);
  let dropInfo = $state<ModpackInfo | null>(null);
  const isPack = (p: string) => /\.(mrpack|zip)$/i.test(p);

  // 视频（视频背景、背景库中的视频预览）被移除后，WebView2 不会马上把解码器占用的内存还给系统（#7），
  // 稍后请它回收一次；短时间内多次移除只回收一次
  $effect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const hasVideo = (n: Node) => n instanceof HTMLVideoElement || (n instanceof Element && n.querySelector("video") !== null);
    const observer = new MutationObserver((records) => {
      if (!records.some((r) => [...r.removedNodes].some(hasVideo))) return;
      clearTimeout(timer);
      timer = setTimeout(() => void api.trimWebviewMemory().catch(() => {}), 1500);
    });
    observer.observe(document.body, { childList: true, subtree: true });
    return () => {
      observer.disconnect();
      clearTimeout(timer);
    };
  });

  $effect(() => {
    let unlisten: (() => void) | undefined;
    let alive = true;
    getCurrentWebview()
      .onDragDropEvent(async (e) => {
        const p = e.payload;
        if (p.type === "enter") dragging = !!app.dropTarget || p.paths.some(isPack);
        else if (p.type === "leave") dragging = false;
        else if (p.type === "drop") {
          const was = dragging;
          dragging = false;
          // 资源管理页面：导入到当前类别
          if (app.dropTarget) {
            if (p.paths.length) app.dropTarget.drop(p.paths);
            return;
          }
          const file = p.paths.find(isPack);
          if (!was || !file) return;
          try {
            dropInfo = await api.readModpackFile(file);
            dropSource = { type: "file", path: file };
            dropOpen = true;
          } catch (err) {
            showError(err, "无法读取整合包");
          }
        }
      })
      .then((u) => (alive ? (unlisten = u) : u()))
      .catch(() => {});
    return () => {
      alive = false;
      unlisten?.();
    };
  });

  let systemDark = $state(window.matchMedia("(prefers-color-scheme: dark)").matches);

  $effect(() => {
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    const on = (e: MediaQueryListEvent) => (systemDark = e.matches);
    mq.addEventListener("change", on);
    return () => mq.removeEventListener("change", on);
  });

  // 直接显示在背景上的文字（标题栏、主页标题等）用白字还是黑字；自动时按背景实际显示的明暗选择。
  // 毛玻璃的颜色为「跟随背景」时也按这个结果选择（白字配黑色玻璃、黑字配白色玻璃），全部文字的颜色保持一致。
  const bgText = $derived.by(() => {
    const mode = app.settings?.textColor ?? "auto";
    const theme = app.settings?.theme ?? "system";
    const dark = theme === "dark" || (theme === "system" && systemDark);
    return mode === "light" || mode === "dark"
      ? mode
      : textOnBackground(background.luminance, background.preview ?? background.saved, dark);
  });
  $effect(() => {
    document.documentElement.dataset.bgText = bgText;
  });

  // 主题与主题色
  $effect(() => {
    const s = app.settings;
    const theme = s?.theme ?? "system";
    const dark = theme === "dark" || (theme === "system" && systemDark);
    const root = document.documentElement;
    root.dataset.theme = dark ? "dark" : "light";
    root.dataset.corner = s?.corner ?? "glass";
    root.dataset.layout = s?.layout === "ultraMinimal" ? "ultraMinimal" : "minimal";
    // 玻璃底板直接使用设定值，小控件可另用较实的底色。
    const glass = Math.min(0.95, Math.max(0.2, s?.glassOpacity ?? 0.2));
    root.style.setProperty("--glass-pct", `${Math.round(glass * 100)}%`);
    root.style.setProperty("--glass-strong-pct", `${Math.round(Math.min(0.97, glass + 0.18) * 100)}%`);
    const blur = Math.min(40, Math.max(0, s?.glassBlur ?? 10));
    root.style.setProperty("--glass-blur-px", `${blur}px`);
    // 「跟随背景」：按背景实际显示的明暗在白色 / 黑色玻璃之间切换
    const tint = s?.glassColor === "auto"
      ? glassOnBackground(bgText, !!(background.preview ?? background.saved).selection && !background.error, dark)
      : s?.glassColor;
    if (tint && /^#[0-9a-f]{6}$/i.test(tint)) {
      root.setAttribute("data-glass-tint", "");
      root.style.setProperty("--glass-tint", tint);
      const lightText = luminance(tint) < 0.179;
      root.style.setProperty("--glass-tint-ink", lightText ? "#fff" : "#000");
      root.style.setProperty("--glass-text-outline", lightText ? "#151515" : "#fff");
    } else {
      root.removeAttribute("data-glass-tint");
      root.style.removeProperty("--glass-tint");
      root.style.removeProperty("--glass-tint-ink");
      root.style.removeProperty("--glass-text-outline");
    }
    const accent = s?.accent || "#E8590C";
    root.style.setProperty("--accent", accent);
    root.style.setProperty("--accent-ink", readableOn(accent));
  });

  function luminance(hex: string) {
    const m = /^#?([0-9a-f]{6})$/i.exec(hex);
    if (!m) return 0;
    const n = parseInt(m[1], 16);
    const [r, g, b] = [(n >> 16) & 255, (n >> 8) & 255, n & 255].map((c) => {
      const v = c / 255;
      return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  }

  function readableOn(hex: string) {
    return luminance(hex) > 0.4 ? "#1b1209" : "#fffaf3";
  }

  $effect(() => {
    init()
      .catch((e) => showError(e, "初始化失败"))
      .finally(async () => {
        ready = true;
        // 内容渲染完成后再显示窗口，避免白屏闪烁。
        // 注意：窗口隐藏时 requestAnimationFrame 不会触发，这里用 tick + setTimeout
        await tick();
        setTimeout(() => api.appReady().catch(() => {}), 16);
        // 启动后稍等再检查更新，不影响启动速度
        if (app.settings?.autoCheckUpdate) setTimeout(() => checkUpdate(false), 3000);
      });
  });

  // 手机版（Android）：没有窗口，不显示标题栏
  const mobile = /Android/i.test(navigator.userAgent);
  $effect(() => {
    document.documentElement.classList.toggle("mobile", mobile);
  });

  // 禁用浏览器默认右键菜单与部分快捷键，让它更像原生应用
  function onContext(e: MouseEvent) {
    const t = e.target as HTMLElement;
    if (!t.closest("input, textarea, .selectable")) e.preventDefault();
  }
</script>

<svelte:window oncontextmenu={onContext} />

<BackgroundLayer />
<div class="shell">
  {#if !mobile}<TitleBar />{/if}
  <div class="body">
    <Sidebar />
    <main class="content" class:launch-home={app.page === "launch"}>
      {#if ready}
        {#key app.page === "mods" ? "download" : app.page}
          <div class="page" in:page style:padding-bottom={dockPad}>
            {#if app.page === "launch"}
              <Launch />
            {:else if app.page === "instances"}
              <Instances />
            {:else if app.page === "download" || app.page === "mods"}
              <!-- 下载游戏与下载资源合并在一个页面里，用顶部的选项切换 -->
              <Mods games />
            {:else if app.page === "multiplayer"}
              <Multiplayer />
            {:else if app.page === "accounts"}
              <Accounts />
            {:else if app.page === "settings"}
              <Settings />
            {/if}
          </div>
        {/key}
      {/if}
      <TaskDock />
    </main>
  </div>
</div>

{#if dragging}
  <div class="drop-hint" transition:page={{ y: 0, duration: 160 }}>
    <div class="drop-card">
      {#if app.dropTarget}
        <strong>松开以导入{app.dropTarget.label}</strong>
        <span>文件会复制到当前版本中</span>
      {:else}
        <strong>松开以导入整合包</strong>
        <span>支持 Modrinth（.mrpack）与 CurseForge（.zip）整合包</span>
      {/if}
    </div>
  </div>
{/if}
<UpdateDialog />
<ModpackInstall bind:open={dropOpen} source={dropSource} title={dropInfo?.name ?? ""} info={dropInfo} />

<Toasts />
<LogViewer />
<CrashDialog />

<style>
  .drop-hint {
    position: fixed;
    inset: var(--titlebar-h) 0 0 0;
    z-index: 60;
    display: grid;
    place-items: center;
    background: color-mix(in srgb, var(--accent) 16%, rgba(0, 0, 0, 0.35));
    pointer-events: none;
  }
  .drop-card {
    display: flex;
    flex-direction: column;
    align-items: center;
    gap: 6px;
    padding: 34px 48px;
    background: var(--card);
    color: var(--ink);
    border: 2px dashed var(--accent);
    border-radius: var(--radius-lg, 0);
    box-shadow: var(--shadow);
  }
  .drop-card strong {
    font-size: 20px;
  }
  .drop-card span {
    font-size: 12px;
    color: var(--muted);
  }
  .shell {
    position: relative;
    z-index: 2;
    height: 100%;
    display: flex;
    flex-direction: column;
  }
  .body {
    flex: 1;
    display: flex;
    min-height: 0;
  }
  .content {
    position: relative;
    flex: 1;
    min-width: 0;
    overflow: hidden;
  }
  .page {
    position: absolute;
    inset: 0;
    overflow-y: auto;
    padding: 22px 28px 28px;
  }
</style>
