// 与 Rust 后端通信：类型定义 + command 封装 + 事件订阅。

import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type DownloadSource = "auto" | "official" | "bmclapi";
export type Isolation = "off" | "modded" | "nonRelease" | "moddedAndNonRelease" | "all";
export type AfterLaunch = "keep" | "hide" | "close";
export type Theme = "system" | "light" | "dark";

export interface Settings {
  gameDir: string | null;
  downloadSource: DownloadSource;
  versionSource: DownloadSource;
  communitySource: DownloadSource;
  concurrency: number;
  speedLimitKb: number;
  modFilename: "original" | "zhPrefix" | "zhSuffix";
  modTitle: "translated" | "filename";
  isolation: Isolation;
  javaPath: string | null;
  autoDownloadJava: boolean;
  memoryAuto: boolean;
  maxMemoryMb: number;
  minMemoryMb: number;
  jvmArgs: string;
  gameArgs: string;
  customResolution: boolean;
  windowWidth: number;
  windowHeight: number;
  fullscreen: boolean;
  server: string;
  afterLaunch: AfterLaunch;
  theme: Theme;
  accent: string;
  corner: "sharp" | "rounded" | "glass";
  layout: "minimal" | "ultraMinimal";
  glassOpacity: number;
  glassBlur: number;
  glassColor: string | null;
  selectedInstance: string | null;
  selectedAccount: string | null;
  msClientId: string;
  defaultChinese: boolean;
  curseforgeApiKey: string;
  gc: "auto" | "g1" | "zgc" | "none";
  preLaunchCommand: string;
  preLaunchWait: boolean;
  highPerformanceGpu: boolean;
  autoCheckUpdate: boolean;
  optimizeMemory: boolean;
  skippedUpdate: string;
  /** 主页版本名称左边显示版本图标 */
  titleIcon: boolean;
  /** 标题栏左上角的文字；为空时显示 RCL */
  titleText: string;
  /** 直接显示在背景上的文字颜色：auto 按背景明暗自动选择 */
  textColor: "auto" | "light" | "dark";
  /** 在「启动游戏」上方显示版本选择（默认关闭） */
  quickVersionSwitch: boolean;
}

export interface MemoryStatus {
  totalMb: number;
  availableMb: number;
  /** 启动当前实例时分配给游戏的内存 */
  gameMb: number;
  /** 是否支持内存优化（仅 Windows） */
  supported: boolean;
}

export interface OptimizeResult {
  before: { totalMb: number; availableMb: number };
  after: { totalMb: number; availableMb: number };
  full: boolean;
}

export interface UpdateInfo {
  version: string;
  current: string;
  notes: string;
  pageUrl: string;
  kind: "apk" | "nsis" | "msi" | "portable" | "appImage" | "manual";
  canInstall: boolean;
  size: number;
}

export interface ExportEntry {
  name: string;
  isDir: boolean;
  files: number;
  size: number;
  default: boolean;
}

export interface ExportRequest {
  instance: string;
  path: string;
  name: string;
  version: string;
  summary: string;
  entries: string[];
  online: boolean;
}

export interface AppInfo {
  name: string;
  version: string;
  portable: boolean;
  configDir: string;
  gameDir: string;
  defaultGameDir: string;
  memory: { totalMb: number; availableMb: number };
  os: string;
  arch: string;
}

export interface VersionItem {
  id: string;
  kind: "release" | "snapshot" | "old_beta" | "old_alpha" | string;
  releaseTime: string;
}

export interface VersionList {
  latestRelease: string;
  latestSnapshot: string;
  versions: VersionItem[];
}

export type LoaderKind = "fabric" | "quilt" | "forge" | "neoforge";

export interface InstanceInfo {
  id: string;
  mcVersion: string;
  kind: string;
  loader: { kind: LoaderKind; version: string } | null;
  optifine: string | null;
  releaseTime: string;
  error: string | null;
  isolated: boolean;
  gameDir: string;
  lastPlayed: number | null;
  running: boolean;
  /** 自定义版本图标的本地路径；null 表示使用默认图标 */
  icon: string | null;
  /** 已收藏：在版本列表中置顶 */
  favorite: boolean;
}

export interface OptiFineVersion {
  mcVersion: string;
  type: string;
  patch: string;
  filename: string;
  forge: string | null;
  preview: boolean;
}

export interface LoaderVersion {
  version: string;
  display: string;
  stable: boolean;
}

export type Platform = "modrinth" | "curseforge";
/** 搜索来源：聚合两个平台，或只搜一个 */
export type SearchPlatform = "all" | Platform;

/** 中文搜索匹配到的 Mod（来自 Mod 中文名数据库） */
export interface ZhMatch {
  wikiId: number;
  zh: string;
  en: string;
  keyword: string;
  curseforgeSlug: string | null;
  modrinthSlug: string | null;
  exact: boolean;
}

export interface SearchRequest {
  platform: SearchPlatform;
  query: SearchQuery;
  modrinthOffset: number;
  curseforgeOffset: number;
  modrinthTotal: number | null;
  curseforgeTotal: number | null;
}

export interface SearchResponse {
  hits: ProjectHit[];
  modrinthOffset: number;
  curseforgeOffset: number;
  modrinthTotal: number | null;
  curseforgeTotal: number | null;
  converted: ZhMatch | null;
  alternatives: ZhMatch[];
}
export type ContentType = "mod" | "resourcepack" | "shader" | "modpack";
export type SortBy = "relevance" | "downloads" | "updated" | "newest";

export interface SearchQuery {
  query: string;
  contentType: ContentType;
  gameVersion: string | null;
  loader: LoaderKind | null;
  sort: SortBy;
  offset: number;
  limit: number;
}

export interface ProjectHit {
  platform: Platform;
  id: string;
  slug: string;
  title: string;
  description: string;
  author: string;
  iconUrl: string | null;
  /** 简介的中文翻译（MCIM），搜索后由前端补充 */
  zhDescription?: string;
  /** 中文名（后端从 Mod 中文名数据库或常用译名表填入） */
  zhName?: string | null;
  downloads: number;
  categories: string[];
  contentType: ContentType;
  updated: string;
}

export interface ContentFile {
  url: string;
  filename: string;
  sha1: string | null;
  size: number;
  primary: boolean;
}

export interface ContentVersion {
  platform: Platform;
  id: string;
  projectId: string;
  name: string;
  versionNumber: string;
  gameVersions: string[];
  loaders: string[];
  releaseType: string;
  published: string;
  downloads: number;
  files: ContentFile[];
  dependencies: { projectId: string | null; versionId: string | null; kind: string }[];
}

export interface PlanItem {
  projectId: string;
  title: string;
  version: ContentVersion;
  installed: boolean;
  requiredBy: string | null;
}

export interface MissingDep {
  projectId: string;
  title: string;
  requiredBy: string;
  reason: string;
}

export interface Plan {
  items: PlanItem[];
  optional: PlanItem[];
  incompatible: MissingDep[];
  missing: MissingDep[];
}

export interface InstanceContext {
  id: string;
  mcVersion: string;
  loader: LoaderKind | null;
  gameDir: string;
}

export interface VersionRef {
  projectId: string;
  versionId: string;
}

export interface ModpackInfo {
  format: "modrinth" | "curseforge";
  name: string;
  version: string;
  summary: string;
  mcVersion: string;
  loader: { kind: LoaderKind; version: string } | null;
  fileCount: number;
}

export type PackSource =
  | { type: "file"; path: string }
  | { type: "online"; platform: Platform; projectId: string; versionId: string };

export type FileKind = "mod" | "resourcepack" | "shader" | "save";

/** 实例中的资源包、光影包或存档 */
export interface LocalFile {
  name: string;
  title: string;
  description: string;
  icon: string | null;
  size: number;
  /** Unix 秒 */
  modified: number;
  dir: boolean;
  active: boolean;
  detail: string | null;
}

export interface LocalMod {
  filename: string;
  enabled: boolean;
  modId: string;
  name: string;
  version: string;
  description: string;
  authors: string[];
  icon: string | null;
  loader: string;
  size: number;
  source: { platform: Platform; projectId: string; versionId: string; title: string; versionNumber: string } | null;
  zhName?: string | null;
}

export interface ModUpdate {
  filename: string;
  title: string;
  current: string;
  latest: ContentVersion;
}

export interface InstanceConfig {
  mcVersion: string | null;
  isolation: boolean | null;
  javaPath: string | null;
  maxMemoryMb: number | null;
  jvmArgs: string | null;
  server: string | null;
  lastPlayed: number | null;
  /** 启动前是否补全文件；null 表示默认（补全） */
  checkFiles: boolean | null;
  /** 自定义图标文件名（只读，通过 setInstanceIcon 修改） */
  icon: string | null;
  /** 已收藏（只读，通过 setInstanceFavorite 修改） */
  favorite?: boolean;
}

export type AccountKind =
  | { type: "offline" }
  | { type: "microsoft" }
  | { type: "yggdrasil"; server: string; serverName: string };

export interface Account {
  id: string;
  kind: AccountKind;
  name: string;
  uuid: string;
  skin?: string | null;
}

export type LauncherKind = "official" | "hmcl" | "pcl" | "prism" | "multiMc" | "folder";

export interface ImportLocation {
  kind: LauncherKind;
  label: string;
  path: string;
}

export interface ImportInstance {
  name: string;
  mcVersion: string;
  loader: { kind: LoaderKind; version: string } | null;
  filesDir: string;
  layout: "isolated" | "shared";
  mods: number;
  saves: number;
  problem: string | null;
}

export interface ImportScan {
  kind: LauncherKind;
  label: string;
  root: string;
  instances: ImportInstance[];
  offlineAccounts: string[];
}

export interface YggProfile {
  id: string;
  name: string;
}

export interface YggServerInfo {
  apiRoot: string;
  name: string;
  registerUrl: string | null;
}

export type YggLoginResult =
  | { type: "done"; account: Account }
  | { type: "choose"; flowId: number; serverName: string; profiles: YggProfile[] };

export interface MsLoginStart {
  flowId: number;
  userCode: string;
  verificationUri: string;
  expiresIn: number;
  interval: number;
}

export interface JavaInstall {
  path: string;
  version: string;
  major: number;
  arch: string;
}

export interface Progress {
  totalFiles: number;
  doneFiles: number;
  failedFiles: number;
  totalBytes: number;
  doneBytes: number;
  speed: number;
}

export interface ErrorInfo {
  message: string;
  hint: string;
}

export type TaskState = "running" | "done" | "failed" | "cancelled";

export interface TaskEvent {
  id: number;
  title: string;
  stage: string;
  progress: Progress | null;
  state: TaskState;
  error: ErrorInfo | null;
}

export interface LogLine {
  text: string;
  stderr: boolean;
}

export interface GameExit {
  code: number | null;
  crashed: boolean;
  crashReport: string | null;
  causes: { reason: string; solution: string }[];
  tail: string[];
}

export type GameEvent =
  | { type: "spawned"; instance: string; pid: number; command: string }
  | { type: "started"; instance: string }
  | { type: "log"; instance: string; lines: LogLine[] }
  | { type: "exit"; instance: string; exit: GameExit };

/** 后端返回的错误（中文原因 + 解决办法）。 */
export class AppError extends Error {
  hint: string;
  constructor(info: ErrorInfo) {
    super(info.message);
    this.hint = info.hint;
  }
}

function toError(e: unknown): AppError {
  if (e instanceof AppError) return e;
  if (e && typeof e === "object" && "message" in e) {
    const o = e as { message: string; hint?: string };
    return new AppError({ message: o.message, hint: o.hint ?? "" });
  }
  return new AppError({ message: String(e), hint: "" });
}

async function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(cmd, args);
  } catch (e) {
    throw toError(e);
  }
}

export interface AccountProfile {
  id: string; name: string;
  skins: { id: string; state: string; url: string; alias: string }[];
  capes: { id: string; state: string; url: string; alias: string }[];
}
export const api = {
  accountProfile: (id: string) => invoke<AccountProfile>("account_profile", { id }),
  accountUploadSkin: (id: string, path: string, variant: string) => invoke<void>("account_upload_skin", { id, path, variant }),
  accountSetCape: (id: string, capeId: string | null) => invoke<void>("account_set_cape", { id, capeId }),
  accountSaveSkin: (id: string, path: string) => invoke<void>("account_save_skin", { id, path }),
  appInfo: () => call<AppInfo>("app_info"),
  appReady: () => call<void>("app_ready"),
  getSettings: () => call<Settings>("get_settings"),
  saveSettings: (settings: Settings) => call<void>("save_settings", { settings }),

  versionList: (refresh = false) => call<VersionList>("version_list", { refresh }),

  listInstances: () => call<InstanceInfo[]>("list_instances"),
  loaderVersions: (kind: LoaderKind, mc: string) => call<LoaderVersion[]>("loader_versions", { kind, mc }),
  installInstance: (
    version: string,
    name: string,
    loader: { kind: LoaderKind; version: string } | null,
    withApi = true,
    optifine: OptiFineVersion | null = null,
    shaderMod = false,
  ) => call<number>("install_instance", { version, name, loader, withApi, optifine, shaderMod }),
  optifineVersions: (mc: string) => call<OptiFineVersion[]>("optifine_versions", { mc }),
  shaderModFor: (mc: string, loader: LoaderKind | null) =>
    call<{ name: string; version: string } | null>("shader_mod_for", { mc, loader }),
  repairInstance: (id: string) => call<number>("repair_instance", { id }),
  deleteInstance: (id: string) => call<void>("delete_instance", { id }),
  renameInstance: (id: string, name: string) => call<string>("rename_instance", { id, name }),
  /** 设置自定义版本图标；path 为 null 时恢复默认图标 */
  setInstanceIcon: (id: string, path: string | null) => call<void>("set_instance_icon", { id, path }),
  setInstanceFavorite: (id: string, favorite: boolean) => call<void>("set_instance_favorite", { id, favorite }),
  getInstanceConfig: (id: string) => call<InstanceConfig>("get_instance_config", { id }),
  saveInstanceConfig: (id: string, config: InstanceConfig) =>
    call<void>("save_instance_config", { id, config }),
  selectInstance: (id: string | null) => call<void>("select_instance", { id }),
  openInstanceDir: (id: string, sub = "root") => call<void>("open_instance_dir", { id, sub }),
  openGameDir: () => call<void>("open_game_dir"),
  openFile: (path: string) => call<void>("open_file", { path }),
  readGameFile: (path: string) => call<string>("read_game_file", { path }),

  listAccounts: () => call<{ accounts: Account[]; selected: string | null }>("list_accounts"),
  addOfflineAccount: (name: string) =>
    call<{ account: Account; warning: string | null }>("add_offline_account", { name }),
  removeAccount: (id: string) => call<void>("remove_account", { id }),
  refreshOfflineSkin: (id: string) => call<Account>("refresh_offline_skin", { id }),
  selectAccount: (id: string) => call<void>("select_account", { id }),

  msLoginStart: () => call<MsLoginStart>("ms_login_start"),
  msLoginFinish: (flowId: number) => call<Account>("ms_login_finish", { flowId }),
  msLoginCancel: (flowId: number) => call<void>("ms_login_cancel", { flowId }),
  msBrowserStart: () => call<{ flowId: number; url: string }>("ms_browser_start"),
  msBrowserFinish: (flowId: number) => call<Account>("ms_browser_finish", { flowId }),
  msRefreshAccount: (id: string) => call<Account>("ms_refresh_account", { id }),
  importLocations: () => call<ImportLocation[]>("import_locations"),
  importScan: (path: string) => call<ImportScan>("import_scan", { path }),
  importInstances: (items: ImportInstance[]) =>
    call<number[]>("import_instances", {
      items: items.map((i) => ({
        sourceName: i.name,
        mcVersion: i.mcVersion,
        loader: i.loader,
        filesDir: i.filesDir,
        layout: i.layout,
      })),
    }),
  importAccounts: (names: string[]) => call<number>("import_accounts", { names }),
  yggResolve: (server: string) => call<YggServerInfo>("ygg_resolve", { server }),
  yggLogin: (server: string, username: string, password: string) =>
    call<YggLoginResult>("ygg_login", { server, username, password }),
  yggSelect: (flowId: number, profileId: string) => call<Account>("ygg_select", { flowId, profileId }),
  yggCancel: (flowId: number) => call<void>("ygg_cancel", { flowId }),
  yggRefreshAccount: (id: string) => call<Account>("ygg_refresh_account", { id }),

  contentTranslations: (platform: Platform, ids: string[]) =>
    call<Record<string, string>>("content_translations", { platform, ids }),
  contentSearch: (req: SearchRequest) => call<SearchResponse>("content_search", { req }),
  contentInstance: (id: string) => call<InstanceContext>("content_instance", { id }),
  contentVersions: (platform: Platform, projectId: string, contentType: ContentType, instance: string | null) =>
    call<ContentVersion[]>("content_versions", { platform, projectId, contentType, instance }),
  contentProject: (platform: Platform, projectId: string) => call<ProjectHit>("content_project", { platform, projectId }),
  contentPlan: (platform: Platform, instance: string, contentType: ContentType, roots: VersionRef[]) =>
    call<Plan>("content_plan", { platform, instance, contentType, roots }),
  contentInstall: (platform: Platform, instance: string, contentType: ContentType, roots: VersionRef[]) =>
    call<number>("content_install", { platform, instance, contentType, roots }),

  readModpackFile: (path: string) => call<ModpackInfo>("read_modpack_file", { path }),
  installModpack: (source: PackSource, name: string | null) => call<number>("install_modpack", { source, name }),
  exportEntries: (instance: string) => call<ExportEntry[]>("export_entries", { instance }),
  exportModpack: (req: ExportRequest) => call<number>("export_modpack", { req }),
  memoryStatus: () => call<MemoryStatus>("memory_status"),
  optimizeMemory: (elevate: boolean) => call<OptimizeResult>("optimize_memory", { elevate }),
  trimWebviewMemory: () => call<void>("trim_webview_memory"),
  checkUpdate: () => call<UpdateInfo | null>("check_update", {
    currentVersion: (window as unknown as { RclGame?: { appVersion?: () => string } }).RclGame?.appVersion?.() ?? null,
  }),
  downloadUpdate: () => call<number>("download_update"),
  applyUpdate: () => call<void>("apply_update"),

  modsList: (instance: string) => call<LocalMod[]>("mods_list", { instance }),
  modSetEnabled: (instance: string, filename: string, enabled: boolean) =>
    call<string>("mod_set_enabled", { instance, filename, enabled }),
  modDelete: (instance: string, filenames: string[]) => call<void>("mod_delete", { instance, filenames }),
  modsCheckUpdates: (instance: string) => call<ModUpdate[]>("mods_check_updates", { instance }),
  modsUpdate: (instance: string, updates: ModUpdate[]) => call<number>("mods_update", { instance, updates }),
  filesList: (instance: string, kind: FileKind) => call<LocalFile[]>("files_list", { instance, kind }),
  fileSetActive: (instance: string, kind: FileKind, name: string, active: boolean) =>
    call<void>("file_set_active", { instance, kind, name, active }),
  filesImport: (instance: string, kind: FileKind, paths: string[]) => call<string[]>("files_import", { instance, kind, paths }),
  saveExportZip: (instance: string, name: string) => call<string>("save_export_zip", { instance, name }),
  filesDelete: (instance: string, kind: FileKind, names: string[]) => call<void>("files_delete", { instance, kind, names }),

  scanJava: (refresh = false) => call<JavaInstall[]>("scan_java", { refresh }),
  probeJava: (path: string) => call<JavaInstall>("probe_java", { path }),

  cancelTask: (id: number) => call<boolean>("cancel_task", { id }),
  /** server：只用于这一次启动的「进入服务器」地址（例如联机房间的本机地址） */
  launch: (id: string, server?: string) => call<number>("launch_instance", { id, server: server ?? null }),
  killGame: (id: string) => call<void>("kill_game", { id }),
};

export function onTask(cb: (e: TaskEvent) => void): Promise<UnlistenFn> {
  return listen<TaskEvent>("task", (e) => cb(e.payload));
}

export function onGame(cb: (e: GameEvent) => void): Promise<UnlistenFn> {
  return listen<GameEvent>("game", (e) => cb(e.payload));
}
