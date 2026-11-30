<script lang="ts">
  import { api, type FileKind, type InstanceConfig, type InstanceInfo, type JavaInstall } from "../lib/api";
  import ResourceManager from "../components/ResourceManager.svelte";
  import { fade } from "svelte/transition";
  import Dropdown from "../components/Dropdown.svelte";
  import Toggle from "../components/Toggle.svelte";
  import { app, refreshInstances, selectInstance, selectedInstance, showError, toast } from "../lib/state.svelte";
  import { KIND_LABEL, LOADER_LABEL, relative } from "../lib/format";
  import Modal from "../components/Modal.svelte";
  import Icon from "../components/Icon.svelte";
  import InstanceIcon from "../components/InstanceIcon.svelte";
  import Segmented from "../components/Segmented.svelte";
  import ModpackInstall from "../components/ModpackInstall.svelte";
  import ImportLauncher from "../components/ImportLauncher.svelte";
  import ExportModpack from "../components/ExportModpack.svelte";
  import { open as openDialog } from "@tauri-apps/plugin-dialog";
  import { page } from "../lib/motion";
  import type { ModpackInfo, PackSource } from "../lib/api";

  let packOpen = $state(false);
  let exportOpen = $state(false);
  let exporting = $state<InstanceInfo | null>(null);
  let migrateOpen = $state(false);
  let packSource = $state<PackSource | null>(null);
  let packInfo = $state<ModpackInfo | null>(null);

  async function importPack() {
    const file = await openDialog({
      title: "选择整合包",
      multiple: false,
      directory: false,
      filters: [{ name: "整合包", extensions: ["mrpack", "zip"] }],
    });
    if (typeof file !== "string") return;
    try {
      packInfo = await api.readModpackFile(file);
      packSource = { type: "file", path: file };
      packOpen = true;
    } catch (e) {
      showError(e, "无法读取整合包");
    }
  }

  $effect(() => {
    refreshInstances();
  });

  // 收藏的版本置顶（排序由后端完成，所有显示版本列表的地方都一致）
  let favBusy = $state<string | null>(null);
  async function toggleFavorite(inst: InstanceInfo) {
    favBusy = inst.id;
    try {
      await api.setInstanceFavorite(inst.id, !inst.favorite);
      await refreshInstances();
    } catch (e) {
      showError(e, "操作失败");
    } finally {
      favBusy = null;
    }
  }

  const current = $derived(selectedInstance());

  let confirmDelete = $state<InstanceInfo | null>(null);
  let deleteOpen = $state(false);

  async function doDelete() {
    if (!confirmDelete) return;
    const id = confirmDelete.id;
    try {
      await api.deleteInstance(id);
      toast("ok", `已删除版本 ${id}`);
      deleteOpen = false;
      await refreshInstances();
    } catch (e) {
      showError(e, "删除失败");
    }
  }

  // 批量管理：多选实例后统一补全文件、设置版本隔离或删除
  let selecting = $state(false);
  let picked = $state<Record<string, boolean>>({});
  let batchBusy = $state(false);
  let batchDeleteOpen = $state(false);
  const pickedList = $derived(app.instances.filter((i) => picked[i.id]));
  const allPicked = $derived(app.instances.length > 0 && pickedList.length === app.instances.length);

  function toggleSelecting() {
    selecting = !selecting;
    picked = {};
  }

  function pickAll() {
    picked = allPicked ? {} : Object.fromEntries(app.instances.map((i) => [i.id, true]));
  }

  // 列表变化后（例如删除）去掉已不存在的实例
  $effect(() => {
    const ids = new Set(app.instances.map((i) => i.id));
    for (const id of Object.keys(picked)) if (!ids.has(id)) delete picked[id];
  });

  async function batchRepair() {
    const list = pickedList.filter((i) => !i.error);
    let started = 0;
    for (const i of list) {
      try {
        await api.repairInstance(i.id);
        started++;
      } catch (e) {
        showError(e, `补全 ${i.id} 失败`);
      }
    }
    if (started) toast("ok", `已开始补全 ${started} 个版本`, "进度见右下角的任务按钮");
  }

  async function batchIsolation(value: "default" | "on" | "off") {
    batchBusy = true;
    try {
      for (const i of pickedList) {
        const config = await api.getInstanceConfig(i.id);
        await api.saveInstanceConfig(i.id, { ...config, isolation: value === "default" ? null : value === "on" });
      }
      toast("ok", `已更新 ${pickedList.length} 个版本的版本隔离设置`);
      await refreshInstances();
    } catch (e) {
      showError(e, "批量设置失败");
    } finally {
      batchBusy = false;
    }
  }

  const pickedRunning = $derived(pickedList.filter((i) => i.running));

  async function batchDelete() {
    batchBusy = true;
    let done = 0;
    // 逐个删除：共用的原版父版本会在最后一个继承它的实例删除时一并清理
    for (const i of pickedList.filter((i) => !i.running)) {
      try {
        await api.deleteInstance(i.id);
        done++;
      } catch (e) {
        showError(e, `删除 ${i.id} 失败`);
      }
    }
    batchBusy = false;
    batchDeleteOpen = false;
    if (done) toast("ok", `已删除 ${done} 个版本`);
    await refreshInstances();
    if (!app.instances.length) selecting = false;
  }

  // 选择实例后回到主页面，游戏只从主页面启动
  async function choose(i: InstanceInfo) {
    await selectInstance(i.id);
    app.page = "launch";
  }

  // 版本详情：资源管理（Mod、材质包、光影包、存档）与版本设置。点版本的设置按钮进入。
  let editing = $state<InstanceInfo | null>(null);
  let detailTab = $state<"resources" | "settings">("resources");
  function storedKind(): FileKind {
    try {
      const k = localStorage.getItem("rc.manageKind");
      if (k === "mod" || k === "resourcepack" || k === "shader" || k === "save") return k;
    } catch {
      /* 忽略 */
    }
    return "mod";
  }
  let manageKind = $state<FileKind>(storedKind());
  $effect(() => {
    try {
      localStorage.setItem("rc.manageKind", manageKind);
    } catch {
      /* 忽略 */
    }
  });
  const manageKinds: { value: FileKind; label: string }[] = [
    { value: "mod", label: "Mod" },
    { value: "resourcepack", label: "材质包" },
    { value: "shader", label: "光影包" },
    { value: "save", label: "存档" },
  ];
  // 从主页面「资源管理」「存档」按钮跳转过来：打开当前版本的资源管理
  $effect(() => {
    const kind = app.manage;
    if (!kind) return;
    const inst = selectedInstance();
    app.manage = null;
    if (inst) void openDetail(inst, "resources", kind);
  });
  function closeDetail() {
    editing = null;
    config = null;
  }
  let config = $state<InstanceConfig | null>(null);
  let isolation = $state<"default" | "on" | "off">("default");
  let memory = $state("");

  let newName = $state("");
  let renaming = $state(false);
  let checkFiles = $state(true);
  // 检测到的 Java（打开版本设置时读取，已有缓存时立即返回）
  let javas = $state<JavaInstall[]>([]);
  const BROWSE = "\u0000browse";

  async function openDetail(i: InstanceInfo, tab: "resources" | "settings" = "resources", kind?: FileKind) {
    editing = i;
    detailTab = tab;
    if (kind) manageKind = kind;
    await loadConfig(i);
  }

  // 读取（或还原）版本设置
  async function loadConfig(i: InstanceInfo) {
    newName = i.id;
    try {
      config = await api.getInstanceConfig(i.id);
      isolation = config.isolation === null ? "default" : config.isolation ? "on" : "off";
      memory = config.maxMemoryMb ? String(config.maxMemoryMb) : "";
      checkFiles = config.checkFiles !== false;
    } catch (e) {
      showError(e);
      return;
    }
    api.scanJava(false).then((list) => (javas = list)).catch(() => {});
  }

  // Java 选择列表：跟随全局、检测到的 Java、当前手动指定的路径、浏览
  const javaOptions = $derived.by(() => {
    const list: { value: string; label: string; hint?: string }[] = [
      { value: "", label: "跟随全局设置", hint: "由启动器自动选择合适的 Java（推荐）" },
      ...javas.map((j) => ({ value: j.path, label: `Java ${j.major}（${j.version} · ${j.arch}）`, hint: j.path })),
    ];
    const path = config?.javaPath ?? "";
    if (path && !javas.some((j) => j.path === path)) list.push({ value: path, label: "手动指定", hint: path });
    list.push({ value: BROWSE, label: "浏览…", hint: "选择电脑上的 java 可执行文件" });
    return list;
  });
  const javaPicked = $derived(javas.find((j) => j.path === config?.javaPath));

  async function pickJava(v: string) {
    if (!config) return;
    if (v !== BROWSE) {
      config.javaPath = v || null;
      return;
    }
    const file = await openDialog({ title: "选择 Java", multiple: false, directory: false }).catch(() => null);
    if (typeof file !== "string") return;
    try {
      const java = await api.probeJava(file);
      if (!javas.some((j) => j.path === java.path)) javas = [...javas, java];
      config.javaPath = java.path;
    } catch (e) {
      showError(e, "这不是有效的 Java");
    }
  }

  const nameChanged = $derived(!!editing && newName.trim() !== "" && newName.trim() !== editing.id);

  // 一键改名：立即生效，版本设置里其他还没保存的修改不受影响
  async function rename() {
    if (!editing || !nameChanged) return;
    renaming = true;
    try {
      const name = await api.renameInstance(editing.id, newName.trim());
      toast("ok", `已改名为 ${name}`);
      await refreshInstances();
      if (app.settings?.selectedInstance === editing.id) app.settings.selectedInstance = name;
      editing = app.instances.find((i) => i.id === name) ?? { ...editing, id: name };
      newName = name;
    } catch (e) {
      showError(e, "改名失败");
    } finally {
      renaming = false;
    }
  }

  // 版本图标：选择图片或恢复默认后立即生效，与改名一样不影响其他未保存的设置
  let iconBusy = $state(false);

  async function changeIcon(reset: boolean) {
    if (!editing) return;
    let path: string | null = null;
    if (!reset) {
      const file = await openDialog({
        title: "选择版本图标",
        multiple: false,
        directory: false,
        filters: [{ name: "图片", extensions: ["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico"] }],
      }).catch(() => null);
      if (typeof file !== "string") return;
      path = file;
    }
    iconBusy = true;
    try {
      const id = editing.id;
      await api.setInstanceIcon(id, path);
      await refreshInstances();
      editing = app.instances.find((i) => i.id === id) ?? editing;
      if (config) config.icon = (await api.getInstanceConfig(id)).icon;
      toast("ok", reset ? "已恢复默认图标" : "版本图标已更新");
    } catch (e) {
      showError(e, "设置图标失败");
    } finally {
      iconBusy = false;
    }
  }

  async function saveConfig() {
    if (!editing || !config) return;
    const mem = parseInt(memory, 10);
    const next: InstanceConfig = {
      ...config,
      isolation: isolation === "default" ? null : isolation === "on",
      maxMemoryMb: Number.isFinite(mem) && mem > 0 ? mem : null,
      jvmArgs: config.jvmArgs?.trim() ? config.jvmArgs : null,
      javaPath: config.javaPath?.trim() ? config.javaPath : null,
      // 默认（补全）不写入配置
      checkFiles: checkFiles ? null : false,
      server: config.server?.trim() ? config.server : null,
    };
    try {
      await api.saveInstanceConfig(editing.id, next);
      config = next;
      toast("ok", "版本设置已保存");
      refreshInstances();
    } catch (e) {
      showError(e, "保存失败");
    }
  }
</script>

{#if editing}
<div class="detail" in:fade={{ duration: 150 }}>
  <div class="page-head">
    <div>
      <div class="kicker">VERSION</div>
      <h1 class="detail-title"><InstanceIcon inst={editing} size={44} /><span>{editing.id}</span>
        {#if current?.id === editing.id}<span class="tag accent">当前</span>{/if}</h1>
      <div class="sub">
        {#if editing.error}{editing.error}{:else}Minecraft {editing.mcVersion} · {KIND_LABEL[editing.kind] ?? editing.kind}
          {#if editing.loader}· {LOADER_LABEL[editing.loader.kind]} {editing.loader.version}{/if}
          · {editing.isolated ? "版本隔离" : "共用目录"}{/if}
      </div>
    </div>
    <div class="tools">
      <button class="btn" onclick={closeDetail}><span class="back"><Icon name="chevron" size={12} /></span> 返回版本列表</button>
      <button class="btn icon" title="打开文件夹" aria-label="打开文件夹" onclick={() => editing && api.openInstanceDir(editing.id).catch((e) => showError(e))}><Icon name="folder" size={14} /></button>
      {#if current?.id !== editing.id}
        <button class="btn primary" disabled={!!editing.error} onclick={() => editing && choose(editing)}>选择</button>
      {/if}
    </div>
  </div>
  <div class="detail-bar">
    <Segmented bind:value={detailTab} options={[{ value: "resources", label: "资源管理" }, { value: "settings", label: "版本设置" }]} />
    {#if detailTab === "resources"}
      <span class="spacer"></span>
      <Segmented bind:value={manageKind} options={manageKinds} />
    {/if}
  </div>
  <div class="detail-body">
    {#if detailTab === "resources"}
      <div class="fill" in:fade={{ duration: 150 }}>
        {#key editing.id}<ResourceManager instance={editing.id} kind={manageKind} />{/key}
      </div>
    {:else}
      <div class="fill scroll" in:fade={{ duration: 150 }}>
        {@render settingsForm()}
        <div class="form-actions">
          <button class="btn" onclick={() => editing && loadConfig(editing)}>还原</button>
          <button class="btn primary" disabled={!config} onclick={saveConfig}>保存</button>
        </div>
      </div>
    {/if}
  </div>
</div>
{:else}
<div class="page-head">
  <div>
    <div class="kicker">VERSIONS</div>
    <h1>版本列表</h1>
    <div class="sub" title={app.info?.gameDir}>共 {app.instances.length} 个 · 游戏目录 <span class="mono">{app.info?.gameDir}</span></div>
  </div>
  <div class="tools">
    <button class="btn icon" title="打开游戏目录" aria-label="打开游戏目录" onclick={() => api.openGameDir().catch((e) => showError(e))}><Icon name="folder" size={14} /></button>
    {#if app.instances.length > 1 || selecting}
      <button class="btn" class:active={selecting} aria-pressed={selecting} onclick={toggleSelecting}>
        <Icon name={selecting ? "x" : "check"} size={14} /> {selecting ? "退出批量管理" : "批量管理"}
      </button>
    {/if}
    <button class="btn" onclick={importPack}><Icon name="box" size={14} /> 导入整合包</button>
    <button class="btn" onclick={() => (migrateOpen = true)}><Icon name="link" size={14} /> 从其他启动器导入</button>
    <button class="btn primary" onclick={() => { app.openGames = true; app.page = "download"; }}><Icon name="plus" size={14} /> 安装新版本</button>
  </div>
</div>

{#if app.instancesLoaded && app.instances.length === 0}
  <div class="empty">
    <h3>这里还空着</h3>
    <p>在「下载」页面安装一个 Minecraft 版本，或者从其他启动器导入已有的游戏。</p>
    <button class="btn" style="margin-top:14px" onclick={() => (migrateOpen = true)}>从其他启动器导入</button>
  </div>
{:else}
  {#if selecting}
    <div class="batch-bar" transition:page={{ y: -6 }}>
      <label class="check">
        <input type="checkbox" checked={allPicked} indeterminate={pickedList.length > 0 && !allPicked} onchange={pickAll} />
        全选
      </label>
      <span class="muted">已选 <strong class="nums">{pickedList.length}</strong> / {app.instances.length}</span>
      <span class="spacer"></span>
      <button class="btn sm" disabled={!pickedList.length || batchBusy} onclick={batchRepair}><Icon name="refresh" size={12} /> 补全文件</button>
      <select
        class="input sm-select"
        disabled={!pickedList.length || batchBusy}
        value=""
        onchange={(e) => {
          const v = e.currentTarget.value as "default" | "on" | "off";
          e.currentTarget.value = "";
          if (v) batchIsolation(v);
        }}
      >
        <option value="" disabled>版本隔离…</option>
        <option value="on">开启隔离</option>
        <option value="off">关闭隔离</option>
        <option value="default">跟随全局</option>
      </select>
      <button class="btn sm danger" disabled={!pickedList.length || batchBusy} onclick={() => (batchDeleteOpen = true)}>
        <Icon name="trash" size={12} /> 删除
      </button>
    </div>
  {/if}
  <div class="list stagger" class:selecting>
    {#each app.instances as inst, i (inst.id)}
      <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
      <article
        class="row"
        class:current={current?.id === inst.id}
        style:--i={i}
        onclick={() => selecting && (picked[inst.id] = !picked[inst.id])}
      >
        {#if selecting}
          <input
            type="checkbox"
            class="pick"
            aria-label={`选择 ${inst.id}`}
            checked={!!picked[inst.id]}
            onclick={(e) => e.stopPropagation()}
            onchange={(e) => (picked[inst.id] = e.currentTarget.checked)}
          />
        {/if}
        <InstanceIcon {inst} />
        <div class="main">
          <h3>
            {inst.id}
            {#if current?.id === inst.id}<span class="tag accent">当前</span>{/if}
            {#if inst.running}<span class="tag accent">运行中</span>{/if}
          </h3>
          {#if inst.error}
            <p class="err">{inst.error}</p>
          {:else}
            <p class="muted">
              Minecraft {inst.mcVersion} · {KIND_LABEL[inst.kind] ?? inst.kind}
              {#if inst.loader}· {LOADER_LABEL[inst.loader.kind]} {inst.loader.version}{/if}
              {#if inst.optifine}· OptiFine {inst.optifine.replaceAll("_", " ")}{/if}
              · {inst.isolated ? "版本隔离" : "共用目录"} · {relative(inst.lastPlayed)}
            </p>
          {/if}
        </div>
        <div class="actions" class:hidden={selecting}>
          <button
            class="btn sm icon fav"
            class:on={inst.favorite}
            title={inst.favorite ? "取消收藏" : "收藏并置顶"}
            aria-label={inst.favorite ? `取消收藏 ${inst.id}` : `收藏 ${inst.id}`}
            aria-pressed={inst.favorite}
            disabled={favBusy === inst.id}
            onclick={() => toggleFavorite(inst)}
          >
            <Icon name="star" size={14} />
          </button>
          {#if current?.id === inst.id}
            <button class="btn sm pick" disabled>已选择</button>
          {:else}
            <button class="btn sm primary pick" disabled={!!inst.error} onclick={() => choose(inst)}>选择</button>
          {/if}
          <button class="btn sm icon" title="打开文件夹" onclick={() => api.openInstanceDir(inst.id).catch((e) => showError(e))}>
            <Icon name="folder" size={14} />
          </button>
          <button class="btn sm icon" title="补全文件" onclick={() => api.repairInstance(inst.id).catch((e) => showError(e))}>
            <Icon name="refresh" size={14} />
          </button>
          <button
            class="btn sm icon"
            title="导出整合包"
            disabled={!!inst.error}
            onclick={() => {
              exporting = inst;
              exportOpen = true;
            }}
          >
            <Icon name="upload" size={14} />
          </button>
          <button class="btn sm icon" title="版本设置" onclick={() => openDetail(inst)}>
            <Icon name="gear" size={14} />
          </button>
          <button
            class="btn sm icon danger"
            title="删除"
            onclick={() => {
              confirmDelete = inst;
              deleteOpen = true;
            }}
          >
            <Icon name="trash" size={14} />
          </button>
        </div>
      </article>
    {/each}
  </div>
{/if}

{/if}

<Modal bind:open={batchDeleteOpen} title={`删除 ${pickedList.length} 个版本？`} kicker="DELETE" width={460}>
  <p>将删除以下版本的整个目录，<strong>其中开启了版本隔离的会连同存档、Mod 与配置一起删除</strong>。此操作无法撤销。</p>
  <ul class="del-list">
    {#each pickedList as i (i.id)}
      <li>
        <strong>{i.id}</strong>
        <span class="muted small">{i.isolated ? "版本隔离" : "共用目录"}{#if i.running} · 运行中，将跳过{/if}</span>
      </li>
    {/each}
  </ul>
  {#if pickedRunning.length}<p class="muted small">运行中的版本不会被删除，请先关闭游戏。</p>{/if}
  {#snippet actions()}
    <button class="btn" onclick={() => (batchDeleteOpen = false)}>取消</button>
    <button class="btn primary" disabled={batchBusy || pickedList.length === pickedRunning.length} onclick={batchDelete}>
      {batchBusy ? "删除中…" : "确认删除"}
    </button>
  {/snippet}
</Modal>

<ModpackInstall bind:open={packOpen} source={packSource} title={packInfo?.name ?? ""} info={packInfo} />

<Modal bind:open={deleteOpen} title="删除版本？" kicker="DELETE" width={420}>
  <p>
    将删除 <strong>{confirmDelete?.id}</strong> 的整个版本目录{#if confirmDelete?.isolated}，<strong>包括其中的存档、Mod 与配置</strong>{/if}。此操作无法撤销。
  </p>
  {#snippet actions()}
    <button class="btn" onclick={() => (deleteOpen = false)}>取消</button>
    <button class="btn primary" onclick={doDelete}>确认删除</button>
  {/snippet}
</Modal>

{#snippet settingsForm()}
  {#if config}
    <div class="form">
      <div class="field">
        <label for="rename">版本名称</label>
        <div class="rename">
          <input id="rename" class="input" bind:value={newName} disabled={renaming || editing?.running} onkeydown={(e) => e.key === "Enter" && rename()} />
          <button class="btn" disabled={!nameChanged || renaming || editing?.running} onclick={rename}>{renaming ? "改名中…" : "改名"}</button>
        </div>
        {#if editing?.running}<span class="help">游戏运行中，关闭游戏后才能改名。</span>{/if}
      </div>
      <div class="field">
        <span class="label">版本图标</span>
        <div class="icon-row">
          {#if editing}<InstanceIcon inst={editing} size={56} />{/if}
          <button class="btn" disabled={iconBusy} onclick={() => changeIcon(false)}>{iconBusy ? "处理中…" : "选择图片"}</button>
          <button class="btn ghost" disabled={iconBusy || !editing?.icon} onclick={() => changeIcon(true)}>恢复默认</button>
        </div>
        <span class="help">支持 PNG、JPG、WebP、GIF、BMP、ICO，会裁切为正方形；开启「设置 → 标题图标」后显示在主页版本名称左边。</span>
      </div>
      <div class="field">
        <span class="label">版本隔离</span>
        <Segmented
          bind:value={isolation}
          options={[
            { value: "default", label: "跟随全局" },
            { value: "on", label: "开启" },
            { value: "off", label: "关闭" },
          ]}
        />
        <span class="help">开启后，这个版本的存档、Mod、配置都保存在 versions/{editing?.id} 中，互不影响。</span>
      </div>
      <div class="field">
        <label for="mem">最大内存（MB）</label>
        <input id="mem" class="input" type="number" min="512" step="256" placeholder="跟随全局设置" bind:value={memory} />
      </div>
      <div class="field">
        <span class="label">Java</span>
        <Dropdown value={config.javaPath ?? ""} options={javaOptions} onchange={pickJava} />
        {#if config.javaPath}
          <span class="help warn">
            <Icon name="warn" size={12} />
            {#if javaPicked}已指定 Java {javaPicked.major}。{/if}Java 版本与游戏不匹配时，游戏可能无法启动或直接崩溃；不确定时请选「跟随全局设置」。
          </span>
        {/if}
      </div>
      <div class="field">
        <label for="jvm">额外 JVM 参数</label>
        <input id="jvm" class="input mono" placeholder="跟随全局设置" bind:value={config.jvmArgs} />
      </div>
      <div class="field">
        <label for="server">启动后进入服务器</label>
        <input id="server" class="input" placeholder="例如 mc.example.com:25565" bind:value={config.server} />
      </div>
      <div class="field">
        <Toggle bind:checked={checkFiles} label="启动前补全文件" />
        <span class="help" class:warn={!checkFiles}>
          {#if checkFiles}每次启动前检查并补全缺失的游戏文件。{:else}已关闭：启动更快，也不需要联网；但文件缺失或损坏时游戏会无法启动，届时请在版本列表中手动「补全文件」。{/if}
        </span>
      </div>
    </div>
  {/if}
{/snippet}

<ImportLauncher bind:open={migrateOpen} />
<ExportModpack bind:open={exportOpen} instance={exporting} />

<style>
  /* 版本详情占满内容区：资源列表是虚拟滚动，需要确定的高度 */
  .detail {
    height: 100%;
    display: flex;
    flex-direction: column;
  }
  .detail-title {
    display: flex;
    align-items: center;
    gap: 14px;
    min-width: 0;
  }
  .detail-title > span:first-of-type {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .detail-bar {
    display: flex;
    align-items: center;
    gap: 12px;
    margin-bottom: 12px;
  }
  .spacer {
    flex: 1;
  }
  .detail-body {
    flex: 1;
    min-height: 0;
    position: relative;
  }
  .fill {
    position: absolute;
    inset: 0;
  }
  .fill.scroll {
    overflow-y: auto;
    padding-right: 6px;
  }
  .form-actions {
    display: flex;
    justify-content: flex-end;
    gap: 10px;
    margin: 18px 0 6px;
  }
  .back {
    display: inline-flex;
    transform: rotate(180deg);
  }
  .rename {
    display: flex;
    gap: 8px;
  }
  .rename .input {
    flex: 1;
  }
  .icon-row {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .help.warn {
    color: var(--warn, #b45309);
  }
  .help.warn :global(svg) {
    vertical-align: -2px;
  }
  .tools {
    display: flex;
    gap: 10px;
  }
  .list {
    display: flex;
    flex-direction: column;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 16px;
    padding: 14px 6px;
    border-bottom: 1px solid var(--rule);
    transition: background-color var(--t-fast);
  }
  .row:hover {
    background: var(--accent-soft);
  }
  .main {
    flex: 1;
    min-width: 0;
  }
  .main h3 {
    font-size: 19px;
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .main p {
    font-size: 12px;
    margin-top: 2px;
  }
  .err {
    color: var(--danger);
  }
  .actions {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .fav.on {
    color: #e8a317;
  }
  .fav.on :global(svg path) {
    fill: currentColor;
  }
  .pick {
    min-width: 64px;
  }
  .batch-bar {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
    padding: 10px 12px;
    margin-bottom: 8px;
    border: 1.5px solid var(--ink);
    background: var(--card);
    box-shadow: var(--shadow-sm);
    position: sticky;
    top: 0;
    z-index: 2;
  }
  .batch-bar .spacer {
    flex: 1;
  }
  .check {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    cursor: pointer;
    font-weight: 600;
  }
  input[type="checkbox"] {
    accent-color: var(--accent);
    width: 16px;
    height: 16px;
    cursor: pointer;
  }
  .sm-select {
    min-width: 0;
    height: 30px;
    padding: 0 8px;
    font-size: 13px;
  }
  .nums {
    font-variant-numeric: tabular-nums;
  }
  .list.selecting .row {
    cursor: pointer;
  }
  .actions.hidden {
    visibility: hidden;
  }
  .del-list {
    list-style: none;
    padding: 0;
    margin: 12px 0 4px;
    max-height: 240px;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .del-list li {
    display: flex;
    gap: 10px;
    align-items: baseline;
  }
  .small {
    font-size: 12px;
  }
  .form {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }
</style>
