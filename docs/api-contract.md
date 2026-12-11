# YunX RS 前后端 API 契约（v2，全功能）

> 所有 command 在 `src-tauri/src/main.rs` 通过 `tauri::generate_handler!` 注册。
> 前端通过 `window.__TAURI__.core.invoke(name, args)` 调用，事件用 `window.__TAURI__.event.listen`。

## 通用

| command | 参数 | 返回 |
|---|---|---|
| `ping` | — | `string`（版本） |
| `pan_kind` | `shareUrl` | `string?`（网盘名） |
| `open_url` | `url` | —（shell open 外部链接） |

## 解析 / 下载

| command | 参数 | 返回 |
|---|---|---|
| `pan_list` | `shareUrl, cookie, pdirFid` | `PanFile[]` `{fid,file_name,size,dir}` |
| `pan_download` | `shareUrl, cookie, pdirFid, fileIndex, saveDir, useAria2, threads` | `string`（保存路径） |
| `github_parse` | `url` | `{url, file_name}` |
| `download` | `url, fileName, headers` | `string`（保存路径） |

事件：`download-progress` `{file_name, downloaded, total}`

## 下载任务管理（tasks.rs）

| command | 参数 | 返回 |
|---|---|---|
| `task_list` | — | `Task[]` |
| `task_add` | `url, fileName, headers, saveDir, engine, threads` | `taskId`（number/string） |
| `task_pause` | `id` | — |
| `task_resume` | `id` | — |
| `task_cancel` | `id` | — |
| `task_remove` | `id, deleteLocal` | — |
| `task_retry` | `id` | — |

`Task`：`{id, name, url, engine, status: queued|running|paused|done|error|canceled, total, downloaded, speed, save_path, error, created_at}`

事件：`task-updated` `{task: Task}`

## 云盘（cloud.rs）

| command | 参数 | 返回 |
|---|---|---|
| `cloud_platforms` | — | `{id,label,logged_in,nickname}[]` |
| `cloud_list` | `platform, dirToken` | `PanFile[]` |
| `cloud_download` | `platform, fid, fileName, saveDir, engine, threads` | `taskId` |
| `cloud_delete` | `platform, fid` | — |
| `cloud_rename` | `platform, fid, newName` | — |
| `cloud_create_share` | `platform, fid` | `{share_url}` |

## 账号（accounts.rs）

| command | 参数 | 返回 |
|---|---|---|
| `accounts_list` | `platform` | `Account[]` `{id,platform,nickname,cookie,access_token,updated_at}` |
| `account_active` | `platform` | `Account?` |
| `account_set` | `platform, accountId` | —（切换活跃账号） |
| `account_remove` | `platform, accountId` | — |

## 登录（login.rs）

| command | 参数 | 返回 |
|---|---|---|
| `login_start` | `platform` | `sessionId`（打开对应网盘登录页 WebView 窗口） |
| `login_poll` | `sessionId` | `{status: waiting|logged_in|failed|closed, cookie}` |
| `login_cancel` | `sessionId` | — |

## 引擎（provision.rs）

| command | 参数 | 返回 |
|---|---|---|
| `engine_status` | — | `{aria2:{installed,version,running}, gopeed:{installed,version,running}}` |
| `engine_prepare` | `engine`（aria2/gopeed） | 部署/更新（下载 zip→解压→落地） |
| `engine_start` | `engine` | — |
| `engine_stop` | `engine` | — |

## 设置（settings.rs）

| command | 参数 | 返回 |
|---|---|---|
| `settings_get` | — | `{theme_color, bg_color, engine, threads, save_dir, mirror_prefix}` |
| `settings_set` | `key, value` | — |

## 更新

| command | 参数 | 返回 |
|---|---|---|
| `check_update` | — | `{tag, current, has_update, html_url, body}` |

## 前端页面（src/）

单页应用，导航：解析 / 下载 / 云盘 / 设置（关于入口在设置页内）。
- 主题：Material 3 紫色系（primary #6750A4），可调主题色/背景色（设置持久化）
- 自定义标题栏（drag region + 最小化/最大化/关闭）
- 对话框：确认、重命名、引擎准备、更新提示
