/* ============================================================================
 * 云析 · 前端应用（原生 ES Module，无框架 / 无构建步骤）
 * ----------------------------------------------------------------------------
 * 组成：
 *   0. 常量与图标
 *   1. 通用工具（格式化 / 颜色 / DOM）
 *   2. Tauri 桥（invoke / listen / open_url）
 *   3. 全局状态与主题（settings_get 填充，支持深/浅色与自定义主题色）
 *   4. UI：轻提示 toast、对话框 dialog / prompt
 *   5. 路由（页面注册、导航高亮、返回栈）
 *   6. 自定义标题栏窗口控制 + 左侧导航
 *   7. 全局事件（download-progress / task-updated）
 *   8. 解析页（粘贴链接 → 识别网盘 → 目录浏览 / GitHub 直链 → 下载）
 *   9. 下载页（任务列表 / 进度 / 暂停 / 继续 / 取消 / 重试 / 删除）
 *  10. 启动（读设置 → 加载 src/pages/*.js → 进入首页）
 *
 * 对外契约：window.Yunx（见文件末尾），src/pages/*.js 通过它注册页面。
 * ========================================================================== */

/* ------------------------------ 0. 常量 ------------------------------ */
const TAURI = window.__TAURI__ || null;
const HAS_TAURI = !!(TAURI && TAURI.core && typeof TAURI.core.invoke === 'function');

/** 设置默认值（键名与 settings_get 契约保持一致） */
const DEFAULT_SETTINGS = {
  theme: 'dark', // dark | light | auto
  theme_color: '', // 自定义主题色（hex）
  bg_color: '', // 自定义背景色（hex）
  engine: 'builtin', // builtin | aria2 | gopeed
  threads: 8,
  threads_builtin: 8,
  threads_aria2: 16,
  threads_gopeed: 16,
  save_dir: '',
  mirror_prefix: '',
};

/** 页面显示名（提示文案用） */
const PAGE_LABELS = {
  resolve: '解析',
  download: '下载',
  cloud: '账号',
  settings: '设置',
  about: '关于',
};

/** 页面 → 左侧导航高亮项（关于页归属设置页） */
const NAV_OF_PAGE = {
  resolve: 'resolve',
  download: 'download',
  cloud: 'cloud',
  settings: 'settings',
  about: 'settings',
};

/** 下载任务状态 → 文案 / 徽标配色 */
const STATUS_TEXT = {
  queued: '排队中',
  running: '下载中',
  paused: '已暂停',
  done: '已完成',
  error: '失败',
  canceled: '已取消',
};

const STATUS_BADGE = {
  queued: 'is-queued',
  running: 'is-running',
  paused: 'is-paused',
  done: 'is-done',
  error: 'is-error',
  canceled: 'is-canceled',
};

const ACTIVE_STATUSES = new Set(['queued', 'running', 'paused']);

/** 线性图标（24×24，统一 stroke=currentColor） */
const ICON_PATHS = {
  file: '<path d="M7 3.5h7l4 4v13H7z"/><path d="M14 3.5v4.5h4.5"/>',
  folder: '<path d="M3.5 7.5A1.5 1.5 0 0 1 5 6h4l2 2h7.5A1.5 1.5 0 0 1 20 9.5v8A1.5 1.5 0 0 1 18.5 19h-13A1.5 1.5 0 0 1 4 17.5Z"/>',
  download: '<path d="M12 3.5v11"/><path d="m7.5 10 4.5 4.5 4.5-4.5"/><path d="M4.5 19.5h15"/>',
  refresh: '<path d="M20 11a8 8 0 1 0-.7 4.3"/><path d="M20 4v7h-7"/>',
  chevronLeft: '<path d="m14.5 6-6 6 6 6"/>',
  chevronRight: '<path d="m9.5 6 6 6-6 6"/>',
  arrowUp: '<path d="M12 19V5"/><path d="m6 11 6-6 6 6"/>',
  alert: '<path d="M12 3.5 2.8 20h18.4Z"/><path d="M12 9.5v4.5"/><path d="M12 17.3v.4"/>',
};

/* ------------------------------ 1. 通用工具 ------------------------------ */
const $ = (selector, root = document) => root.querySelector(selector);
const $$ = (selector, root = document) => Array.from(root.querySelectorAll(selector));

/** 创建元素：el('div', 'card', '文本') */
function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined && text !== null) node.textContent = String(text);
  return node;
}

/** 创建按钮（统一 type=button，避免任何表单语义） */
function button(text, className, onClick) {
  const node = el('button', className, text);
  node.type = 'button';
  if (onClick) node.addEventListener('click', onClick);
  return node;
}

/** 行内 SVG 图标 */
function icon(name, className = '') {
  const body = ICON_PATHS[name];
  if (!body) return '';
  return (
    '<svg class="' + className + '" viewBox="0 0 24 24" fill="none" stroke="currentColor" ' +
    'stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' + body + '</svg>'
  );
}

/** HTML 转义：所有来自后端/用户的数据进 innerHTML 前必须过这一层 */
function esc(value) {
  return String(value === undefined || value === null ? '' : value).replace(/[&<>"']/g, (ch) => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#39;',
  })[ch]);
}

/** 把任意异常/后端错误统一成可读文本 */
function errorText(err) {
  if (err === undefined || err === null) return '未知错误';
  if (typeof err === 'string') return err;
  if (typeof err.message === 'string' && err.message) return err.message;
  try {
    return JSON.stringify(err);
  } catch (_) {
    return String(err);
  }
}

function num(value, fallback = 0) {
  const n = Number(value);
  return Number.isFinite(n) ? n : fallback;
}

/** 字节数格式化：1536 → 1.5 KB */
function fmtSize(bytes) {
  const n = num(bytes, -1);
  if (n < 0) return '—';
  if (n < 1024) return n + ' B';
  const units = ['KB', 'MB', 'GB', 'TB', 'PB'];
  let value = n;
  let i = -1;
  do {
    value /= 1024;
    i += 1;
  } while (value >= 1024 && i < units.length - 1);
  return value.toFixed(value >= 100 ? 0 : 1) + ' ' + units[i];
}

/** 速度格式化：字节/秒 → 1.2 MB/s */
function fmtSpeed(bytesPerSecond) {
  const value = num(bytesPerSecond);
  return value > 0 ? fmtSize(value) + '/s' : '';
}

/** 相对时间：刚刚 / n 分钟前 / n 小时前 / n 天前 / 日期 */
function relTime(input) {
  if (!input) return '';
  let ms;
  if (typeof input === 'number') ms = input < 1e12 ? input * 1000 : input;
  else ms = Date.parse(input);
  if (!Number.isFinite(ms)) return '';
  const diff = Date.now() - ms;
  if (diff < 0) return '';
  if (diff < 60e3) return '刚刚';
  if (diff < 3600e3) return Math.floor(diff / 60e3) + ' 分钟前';
  if (diff < 86400e3) return Math.floor(diff / 3600e3) + ' 小时前';
  if (diff < 7 * 86400e3) return Math.floor(diff / 86400e3) + ' 天前';
  const date = new Date(ms);
  return date.getFullYear() + '-' + String(date.getMonth() + 1).padStart(2, '0') + '-' + String(date.getDate()).padStart(2, '0');
}

/** 从整段分享文案里提取第一个 http(s) 链接，并去掉结尾标点 */
function extractUrl(text) {
  const match = String(text || '').match(/https?:\/\/[^\s"'<>]+/i);
  if (!match) return '';
  return match[0].replace(/[)，。、；;,.。！!？?]+$/u, '');
}

function debounce(fn, delay) {
  let timer = 0;
  return function debounced(...args) {
    clearTimeout(timer);
    timer = setTimeout(() => fn.apply(this, args), delay);
  };
}

/* --------------------------- 颜色工具（主题派生） --------------------------- */
function normalizeHex(value) {
  const text = String(value || '').trim().toLowerCase();
  const short = text.match(/^#?([0-9a-f])([0-9a-f])([0-9a-f])$/);
  if (short) return '#' + short[1] + short[1] + short[2] + short[2] + short[3] + short[3];
  const full = text.match(/^#?([0-9a-f]{6})$/);
  return full ? '#' + full[1] : '';
}

function hexToRgb(hex) {
  const value = normalizeHex(hex);
  if (!value) return { r: 0, g: 0, b: 0 };
  return {
    r: parseInt(value.slice(1, 3), 16),
    g: parseInt(value.slice(3, 5), 16),
    b: parseInt(value.slice(5, 7), 16),
  };
}

function rgbToHex(rgb) {
  const to = (v) => Math.max(0, Math.min(255, Math.round(v))).toString(16).padStart(2, '0');
  return '#' + to(rgb.r) + to(rgb.g) + to(rgb.b);
}

/** 两色线性混合：t=0 → a，t=1 → b */
function mixHex(a, b, t) {
  const ca = hexToRgb(a);
  const cb = hexToRgb(b);
  const k = Math.max(0, Math.min(1, t));
  return rgbToHex({
    r: ca.r + (cb.r - ca.r) * k,
    g: ca.g + (cb.g - ca.g) * k,
    b: ca.b + (cb.b - ca.b) * k,
  });
}

/** 近似 Rec.709 亮度（0~1） */
function luminance(hex) {
  const c = hexToRgb(hex);
  return (0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b) / 255;
}

/** 在给定底色上取可读前景色 */
function readableOn(hex) {
  return luminance(hex) > 0.55 ? '#141218' : '#F5F3F7';
}

/** 覆盖在主题之上的动态变量（applyTheme 时先清空再按设置写入） */
const DYNAMIC_THEME_VARS = [
  '--primary',
  '--primary-hover',
  '--on-primary',
  '--primary-container',
  '--on-primary-container',
  '--primary-soft',
  '--secondary-container',
  '--on-secondary-container',
  '--surface',
  '--surface2',
  '--surface3',
  '--on',
  '--variant',
  '--outline',
  '--outline-variant',
  '--hover',
];

/** 后端 Settings::default() 的主题色（Material 3 紫），命中时不做动态派生 */
const DEFAULT_ACCENT = '#6750a4';

/** 应用主题：深/浅色 + 自定义主题色/背景色（派生容器色与前景色，保证可读性） */
function applyTheme() {
  const settings = state.settings || {};
  const mode = String(settings.theme || 'dark').toLowerCase();
  const prefersLight = !!(window.matchMedia && window.matchMedia('(prefers-color-scheme: light)').matches);
  const dark = mode === 'light' ? false : mode === 'auto' ? !prefersLight : true;

  const root = document.documentElement;
  root.dataset.theme = dark ? 'dark' : 'light';

  const style = root.style;
  DYNAMIC_THEME_VARS.forEach((name) => style.removeProperty(name));

  const defaultBg = dark ? '#141218' : '#F7F2FA';

  // --- 自定义背景色：派生 surface 层级 / 正文 / 边框 ---
  const bg = normalizeHex(settings.bg_color);
  if (bg) {
    const fg = readableOn(bg);
    style.setProperty('--surface', bg);
    style.setProperty('--surface2', dark ? mixHex(bg, fg, 0.06) : mixHex(bg, '#ffffff', 0.72));
    style.setProperty('--surface3', dark ? mixHex(bg, fg, 0.11) : mixHex(bg, fg, 0.05));
    style.setProperty('--on', fg);
    style.setProperty('--variant', mixHex(fg, bg, 0.32));
    style.setProperty('--outline', mixHex(bg, fg, 0.48));
    style.setProperty('--outline-variant', mixHex(bg, fg, 0.22));
  }

  // --- 自定义主题色：派生 primary 全家桶 ---
  // 后端默认值就是 Material 3 紫（#6750A4）；命中默认值时跳过派生，直接用 CSS 里的
  // 标准 M3 令牌，保证默认外观与设计稿完全一致；只有用户真改过颜色才动态派生。
  const accent = normalizeHex(settings.theme_color);
  if (accent && accent !== DEFAULT_ACCENT) {
    let primary = accent;
    const lum = luminance(primary);
    if (dark && lum < 0.16) primary = mixHex(primary, '#ffffff', 0.38);
    if (!dark && lum > 0.72) primary = mixHex(primary, '#000000', 0.24);

    const primaryRgb = hexToRgb(primary);
    const baseBg = bg || defaultBg;
    style.setProperty('--primary', primary);
    style.setProperty('--primary-hover', dark ? mixHex(primary, '#ffffff', 0.16) : mixHex(primary, '#000000', 0.12));
    style.setProperty('--on-primary', readableOn(primary));
    style.setProperty('--primary-container', dark ? mixHex(primary, baseBg, 0.72) : mixHex(primary, '#ffffff', 0.82));
    style.setProperty('--on-primary-container', dark ? mixHex(primary, '#ffffff', 0.6) : mixHex(primary, '#000000', 0.55));
    style.setProperty('--primary-soft', 'rgba(' + primaryRgb.r + ', ' + primaryRgb.g + ', ' + primaryRgb.b + ', ' + (dark ? 0.18 : 0.12) + ')');
    style.setProperty('--secondary-container', dark ? mixHex(primary, baseBg, 0.6) : mixHex(primary, '#ffffff', 0.82));
    style.setProperty('--on-secondary-container', dark ? mixHex(primary, '#ffffff', 0.72) : mixHex(primary, '#000000', 0.6));
    style.setProperty('--hover', dark ? 'rgba(255, 255, 255, 0.07)' : 'rgba(0, 0, 0, 0.06)');
  }
}

/* ------------------------------ 2. Tauri 桥 ------------------------------ */
/** invoke 包装：统一错误为可读 Error（页面里 catch 后 e.message 即可用） */
async function invoke(command, args) {
  if (!HAS_TAURI) throw new Error('未检测到 Tauri 运行时（请用桌面端打开）');
  try {
    return await TAURI.core.invoke(command, args);
  } catch (err) {
    throw new Error(errorText(err));
  }
}

/** listen 包装：返回取消监听函数；非 Tauri 环境下返回空函数不炸 */
async function listen(eventName, callback) {
  if (!HAS_TAURI || !TAURI.event || typeof TAURI.event.listen !== 'function') return () => {};
  try {
    return await TAURI.event.listen(eventName, callback);
  } catch (err) {
    console.warn('[Yunx] 监听事件失败：' + eventName, err);
    return () => {};
  }
}

/** 外部链接 / 路径：优先后端 open_url，失败退回复制到剪贴板 */
async function openUrl(url) {
  const target = String(url || '').trim();
  if (!target) return;
  try {
    await invoke('open_url', { url: target });
  } catch (err) {
    try {
      await navigator.clipboard.writeText(target);
      toast('无法直接打开，链接已复制到剪贴板', 'info');
    } catch (_) {
      toast('打开链接失败：' + errorText(err), 'error');
    }
  }
}

/* --------------------------- 3. 全局状态与设置 --------------------------- */
const state = {
  settings: { ...DEFAULT_SETTINGS },
  platform: 'quark',
};

/** 读设置值（空串视为未设置，返回兜底值） */
function setting(key, fallback) {
  const value = state.settings ? state.settings[key] : undefined;
  return value === undefined || value === null || value === '' ? fallback : value;
}

/** settings_get 兼容 snake_case / camelCase（后端字段风格未完全统一） */
function normalizeSettings(raw) {
  const out = { ...DEFAULT_SETTINGS };
  if (!raw || typeof raw !== 'object') return out;
  const pick = (...keys) => {
    for (const key of keys) {
      if (raw[key] !== undefined && raw[key] !== null) return raw[key];
    }
    return undefined;
  };
  const theme = pick('theme', 'theme_mode', 'themeMode');
  if (theme !== undefined) out.theme = String(theme);
  const themeColor = pick('theme_color', 'themeColor');
  if (themeColor !== undefined) out.theme_color = String(themeColor || '');
  const bgColor = pick('bg_color', 'bgColor');
  if (bgColor !== undefined) out.bg_color = String(bgColor || '');
  const engine = pick('engine');
  if (engine !== undefined) out.engine = String(engine);
  const threads = pick('threads');
  if (threads !== undefined) out.threads = num(threads, out.threads);
  const tb = pick('threads_builtin');
  if (tb !== undefined) out.threads_builtin = num(tb, out.threads_builtin);
  const ta = pick('threads_aria2');
  if (ta !== undefined) out.threads_aria2 = num(ta, out.threads_aria2);
  const tg = pick('threads_gopeed');
  if (tg !== undefined) out.threads_gopeed = num(tg, out.threads_gopeed);
  const saveDir = pick('save_dir', 'saveDir');
  if (saveDir !== undefined) out.save_dir = String(saveDir || '');
  const mirror = pick('mirror_prefix', 'mirrorPrefix');
  if (mirror !== undefined) out.mirror_prefix = String(mirror || '');
  return out;
}

async function loadSettings() {
  try {
    const raw = await invoke('settings_get');
    state.settings = normalizeSettings(raw);
  } catch (err) {
    state.settings = { ...DEFAULT_SETTINGS };
    // 后端还没实现 settings_get 时静默降级；其它错误提示一次
    if (!/unknown command|not found|不存在|未注册|command .* not found/i.test(errorText(err))) {
      toast('读取设置失败：' + errorText(err), 'error', 4000);
    } else {
      console.warn('[Yunx] settings_get 不可用，使用默认设置');
    }
  }
  applyTheme();
}

/** 保存单项设置：settings_set + 更新共享状态 + 重新应用主题 + 派发事件 */
async function setSetting(key, value) {
  try {
    await invoke('settings_set', { key, value });
  } catch (err) {
    // 由调用方（设置页）负责用户可见的错误提示，这里只记录并继续向上抛出，
    // 避免框架层和页面层同时 toast 同一条错误。
    console.error('[Yunx] 保存设置失败：' + key, err);
    throw err;
  }
  state.settings[key] = value;
  applyTheme();
  window.dispatchEvent(new CustomEvent('yunx:settings', { detail: { key, value } }));
}

/** 当前下载引擎 / 线程数（解析下载时传给后端） */
function currentEngine() {
  const engine = String(setting('engine', 'builtin'));
  return ['builtin', 'aria2', 'gopeed'].includes(engine) ? engine : 'builtin';
}

function currentThreads() {
  // 三个引擎各自独立的线程数设置
  const engine = String(setting('engine', 'builtin') || 'builtin');
  const key = engine === 'aria2' ? 'threads_aria2' : engine === 'gopeed' ? 'threads_gopeed' : 'threads_builtin';
  const limit = engine === 'aria2' ? 16 : 16384;
  const value = Math.round(num(setting(key, engine === 'builtin' ? 8 : 16), 16));
  return Math.min(limit, Math.max(1, value || 8));
}

/* --------------------------- 4. 轻提示与对话框 --------------------------- */
/** 底部轻提示：type = info | success | error */
function toast(message, type = 'info', duration = 2600) {
  const host = document.getElementById('toast-host');
  if (!host) {
    console.log('[toast]', message);
    return;
  }
  const node = el('div', 'toast' + (type === 'error' ? ' is-error' : type === 'success' ? ' is-success' : ''), message);
  host.append(node);
  while (host.children.length > 3) host.firstElementChild.remove();
  window.setTimeout(() => {
    node.classList.add('leaving');
    window.setTimeout(() => node.remove(), 200);
  }, Math.max(1200, duration));
}

/** 正在显示的对话框关闭函数（新对话框打开时先把旧的按取消关掉） */
let activeDialogClose = null;

function appendDialogBody(host, body) {
  if (body === undefined || body === null) return;
  if (Array.isArray(body)) {
    body.forEach((item) => appendDialogBody(host, item));
    return;
  }
  if (body instanceof Node) {
    host.append(body);
    return;
  }
  const text = String(body);
  // 含标签的按 HTML 渲染（调用方自行转义动态数据），纯文本按文本渲染
  if (/<[a-z][\s\S]*>/i.test(text)) host.innerHTML = text;
  else host.textContent = text;
}

/**
 * 通用对话框。
 * @param {object} options
 * @param {string} options.title 标题
 * @param {string|Node|Array} options.body 正文（HTML 字符串 / DOM 节点 / 数组）
 * @param {string} [options.confirmText] 确认按钮文案
 * @param {string} [options.cancelText] 取消按钮文案
 * @param {boolean} [options.danger] 确认按钮是否用危险色
 * @param {boolean} [options.hideCancel] 隐藏取消按钮
 * @param {boolean} [options.dismissible] 点遮罩是否可关（默认 true）
 * @param {function|Promise} [options.onConfirm] 确认回调（可 async，抛错则提示并保持打开）
 * @param {object} [options.input] 输入框配置 { label, value, placeholder, required }
 * @returns {Promise<boolean|string|null>} 带 input 时 resolve 字符串 / null；否则 true / false
 */
function dialog(options = {}) {
  return new Promise((resolve) => {
    if (typeof activeDialogClose === 'function') {
      try {
        activeDialogClose();
      } catch (_) {
        /* 忽略旧对话框关闭异常 */
      }
    }

    const root = document.getElementById('dialog-root');
    root.replaceChildren();
    root.classList.add('open');

    let settled = false;
    const overlay = el('div', 'dialog-overlay');
    const box = el('div', 'dialog');
    box.setAttribute('role', 'dialog');
    box.setAttribute('aria-modal', 'true');

    if (options.title) box.append(el('div', 'dialog-title', options.title));

    const body = el('div', 'dialog-body');
    appendDialogBody(body, options.body);
    if (options.body !== undefined && options.body !== null) box.append(body);

    let inputEl = null;
    if (options.input) {
      if (options.input.label) box.append(el('div', 'field-label', options.input.label));
      inputEl = el('input', 'input');
      inputEl.type = 'text';
      inputEl.value = options.input.value === undefined ? '' : String(options.input.value);
      inputEl.placeholder = options.input.placeholder || '';
      box.append(inputEl);
    }

    const actions = el('div', 'dialog-actions');

    const finish = (value) => {
      if (settled) return;
      settled = true;
      document.removeEventListener('keydown', onKey, true);
      activeDialogClose = null;
      // 退出动画后再清理（淡出 + 轻微下沉）
      root.classList.add('dialog-leaving');
      window.setTimeout(() => {
        root.classList.remove('open', 'dialog-leaving');
        root.replaceChildren();
      }, 180);
      resolve(value);
    };

    const cancel = () => finish(inputEl ? null : false);

    if (!options.hideCancel) {
      actions.append(button(options.cancelText || '取消', 'btn btn-ghost', cancel));
    }

    const confirmBtn = button(options.confirmText || '确定', 'btn' + (options.danger ? ' btn-danger' : ''));
    confirmBtn.addEventListener('click', async () => {
      const value = inputEl ? inputEl.value.trim() : true;
      if (inputEl && options.input && options.input.required !== false && !value) {
        toast('请输入内容', 'error');
        inputEl.focus();
        return;
      }
      confirmBtn.disabled = true;
      try {
        if (typeof options.onConfirm === 'function') await options.onConfirm(value);
        finish(inputEl ? value : true);
      } catch (err) {
        toast('操作失败：' + errorText(err), 'error');
        confirmBtn.disabled = false;
      }
    });
    actions.append(confirmBtn);
    box.append(actions);

    overlay.append(box);
    root.append(overlay);

    const onKey = (event) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        cancel();
      } else if (event.key === 'Enter' && inputEl && event.target === inputEl) {
        event.preventDefault();
        confirmBtn.click();
      }
    };
    document.addEventListener('keydown', onKey, true);

    overlay.addEventListener('mousedown', (event) => {
      if (event.target === overlay && options.dismissible !== false) cancel();
    });

    activeDialogClose = cancel;
    window.requestAnimationFrame(() => {
      try {
        (inputEl || confirmBtn).focus();
        if (inputEl) inputEl.select();
      } catch (_) {
        /* 忽略聚焦异常 */
      }
    });
  });
}

/** 确认框：返回 Promise<boolean> */
function confirmDialog(options = {}) {
  return dialog(options);
}

/** 输入框对话框：返回 Promise<string|null>（取消为 null） */
function promptDialog(options = {}) {
  return dialog({
    ...options,
    input: {
      label: options.label,
      value: options.value,
      placeholder: options.placeholder,
      required: true,
      ...(options.input || {}),
    },
  });
}

/* ------------------------------ 5. 路由 ------------------------------ */
const router = {
  _pages: new Map(),
  _current: '',
  _history: [],

  /** 注册页面：render(container) 往 container 里渲染内容（container 每次导航都是新的） */
  register(name, render) {
    if (typeof render !== 'function') {
      console.warn('[Yunx] 页面注册失败（render 不是函数）：', name);
      return;
    }
    router._pages.set(name, render);
  },

  has(name) {
    return router._pages.has(name);
  },

  current() {
    return router._current;
  },

  /** 切页：清空 #page，新建 .page-body 交给 render */
  async go(name) {
    const render = router._pages.get(name);
    if (!render) {
      console.warn('[Yunx] 页面尚未注册：', name);
      toast('页面「' + (PAGE_LABELS[name] || name) + '」尚未就绪', 'error');
      return false;
    }

    const pageEl = document.getElementById('page');
    if (!pageEl) return false;

    if (name === router._current && pageEl.firstElementChild) {
      pageEl.scrollTo({ top: 0, behavior: 'smooth' });
      return true;
    }

    if (router._current && router._current !== name) {
      router._history.push(router._current);
      if (router._history.length > 20) router._history.shift();
    }

    pageEl.replaceChildren();
    const host = el('div', 'page-body page-enter');
    pageEl.append(host);
    pageEl.scrollTop = 0;
    router._current = name;
    updateNavHighlight();

    try {
      await render(host);
    } catch (err) {
      console.error('[Yunx] 页面渲染失败：' + name, err);
      host.append(errorCard('页面渲染失败：' + errorText(err)));
    }
    return true;
  },

  /** 返回上一页（无历史时回 fallback） */
  back(fallback = 'resolve') {
    const previous = router._history.pop();
    return router.go(previous || fallback);
  },
};

function updateNavHighlight() {
  const navName = NAV_OF_PAGE[router._current] || '';
  $$('.rail-item').forEach((item) => {
    item.classList.toggle('active', item.dataset.tab === navName);
  });
}

/** 通用错误卡片（渲染失败 / 加载失败兜底） */
function errorCard(message) {
  const card = el('div', 'card stack');
  card.append(el('div', 'err', message));
  return card;
}

/** 空状态占位：图标 + 标题 + 说明 + 可选操作按钮 */
function emptyState(iconName, title, subtitle, action) {
  const box = el('div', 'empty-state');
  box.innerHTML =
    icon(iconName) +
    '<div class="empty-title">' + esc(title) + '</div>' +
    (subtitle ? '<div class="empty-sub">' + esc(subtitle) + '</div>' : '');
  if (action) box.append(action);
  return box;
}

/* -------------------- 6. 标题栏窗口控制 + 左侧导航 -------------------- */
function getAppWindow() {
  try {
    const api = window.__TAURI__ && window.__TAURI__.window;
    return api && typeof api.getCurrentWindow === 'function' ? api.getCurrentWindow() : null;
  } catch (err) {
    console.warn('[Yunx] 获取窗口失败', err);
    return null;
  }
}

/**
 * 窗口操作：优先用 @tauri-apps/api 的 Window 实例方法；
 * 不可用时退回核心命令（plugin:window|minimize 等）兜底。
 */
async function windowAction(action) {
  const win = getAppWindow();
  const method = action === 'minimize' ? 'minimize' : action === 'toggle' ? 'toggleMaximize' : 'close';
  if (win && typeof win[method] === 'function') {
    try {
      await win[method]();
      return true;
    } catch (err) {
      console.warn('[Yunx] ' + method + ' 失败，尝试核心命令兜底', err);
    }
  }
  const fallback = {
    minimize: 'plugin:window|minimize',
    toggle: 'plugin:window|toggle_maximize',
    close: 'plugin:window|close',
  }[action];
  try {
    await invoke(fallback, { label: 'main' });
    return true;
  } catch (err) {
    toast('窗口操作失败：' + errorText(err), 'error');
    return false;
  }
}

/** 同步最大化/还原图标（窗口 resize 时刷新） */
async function refreshMaximizedState() {
  const win = getAppWindow();
  if (!win || typeof win.isMaximized !== 'function') return;
  try {
    const maximized = await win.isMaximized();
    document.documentElement.classList.toggle('window-maximized', !!maximized);
  } catch (_) {
    /* 权限不足时保持默认图标 */
  }
}

function initTitleBar() {
  const minimizeBtn = document.getElementById('win-min');
  const maximizeBtn = document.getElementById('win-max');
  const closeBtn = document.getElementById('win-close');
  if (minimizeBtn) minimizeBtn.addEventListener('click', () => windowAction('minimize'));
  if (maximizeBtn) maximizeBtn.addEventListener('click', () => windowAction('toggle'));
  if (closeBtn) closeBtn.addEventListener('click', () => windowAction('close'));

  const win = getAppWindow();
  if (win && typeof win.onResized === 'function') {
    try {
      // onResized 返回 Promise<UnlistenFn>，加载失败不影响窗口功能
      Promise.resolve(win.onResized(() => refreshMaximizedState())).catch(() => {});
    } catch (_) {
      /* 忽略 */
    }
  }
  window.addEventListener('resize', refreshMaximizedState);
  refreshMaximizedState();
}

function initRail() {
  $$('.rail-item').forEach((item) => {
    item.addEventListener('click', () => router.go(item.dataset.tab));
  });
}

/* --------------------------- 7. 全局事件 --------------------------- */
async function initGlobalEvents() {
  await listen('download-progress', (event) => {
    const payload = (event && event.payload) || {};
    if (payload.file_name) onDownloadProgress(payload);
  });

  await listen('task-updated', (event) => {
    const payload = (event && event.payload) || {};
    const task = payload.task || payload;
    if (task && task.id !== undefined && task.id !== null) {
      upsertTask(task);
      syncJobFromTask(task);
    }
  });

  // 兜底轮询：下载页在前台、且存在进行中任务时静默刷新（后端事件缺失也能更新）
  window.setInterval(() => {
    if (document.hidden) return;
    if (!downloadState.host || !downloadState.host.isConnected) return;
    if (downloadState.loading) return;
    if (!downloadState.tasks.some((task) => ACTIVE_STATUSES.has(taskStatus(task)))) return;
    loadTasks(false);
  }, 3000);
}

/* ============================== 8. 解析页 ============================== */
const COOKIE_STORAGE_KEY = 'yunx.cookie';

/** 解析页状态（跨导航保留：输入内容、目录栈、错误等） */
const resolveState = {
  link: '',
  cookie: '',
  kind: '',
  githubHint: false,
  mode: 'input', // input | browse | github | video
  video: null, // 视频解析结果
  loading: false,
  error: '',
  files: [],
  stack: [], // [{ fid, name }]
  dirLoading: false,
  dirError: '',
  ghFile: null,
  ghEls: null,
  host: null,
  kindUrl: '',
  cookieOpen: false,
};

/** 正在下载的文件：file_name → { active, done, error, downloaded, total, path } */
const dlJobs = new Map();

function readStoredCookie() {
  try {
    return localStorage.getItem(COOKIE_STORAGE_KEY) || '';
  } catch (_) {
    return '';
  }
}

let cookieSaveTimer = 0;
function saveCookieSoon() {
  clearTimeout(cookieSaveTimer);
  cookieSaveTimer = window.setTimeout(() => {
    try {
      const value = String(resolveState.cookie || '').trim();
      if (value) localStorage.setItem(COOKIE_STORAGE_KEY, value);
      else localStorage.removeItem(COOKIE_STORAGE_KEY);
    } catch (_) {
      /* 本地存储不可用时忽略 */
    }
  }, 400);
}

/** 当前目录 fid（根目录为 "0"） */
function currentDirFid() {
  const stack = resolveState.stack;
  return stack.length ? String(stack[stack.length - 1].fid) : '0';
}

/** 当前分享链接（输入框里整段文案中提取的 URL） */
function currentShareUrl() {
  return extractUrl(resolveState.link);
}

function renderResolve(host) {
  resolveState.host = host;
  buildResolve(host);
}

/** 重绘解析页（仅在页面仍挂在 DOM 上时） */
function repaintResolve() {
  const host = resolveState.host;
  if (!host || !host.isConnected) return;
  buildResolve(host);
}

function buildResolve(host) {
  host.replaceChildren();
  host.append(buildPageHead('解析', '粘贴分享链接，解析后选择文件下载'));
  if (resolveState.mode === 'browse') {
    host.append(buildBrowseView());
    // 重新挂载列表后，把仍在进行/刚完成的下载进度补画到对应行
    dlJobs.forEach((_job, fileName) => paintJob(fileName));
  } else if (resolveState.mode === 'github') {
    host.append(buildGithubView());
  } else if (resolveState.mode === 'video') {
    host.append(buildVideoView());
  } else {
    host.append(buildResolveInput());
    host.append(buildResolveTips());
  }
}

function buildPageHead(title, subtitle, action) {
  const head = el('div', 'page-head');
  const textBox = el('div', 'grow');
  textBox.append(el('h1', 'page-title', title));
  if (subtitle) textBox.append(el('div', 'page-sub', subtitle));
  head.append(textBox);
  if (action) head.append(action);
  return head;
}

/* ----------------------------- 8.1 输入视图 ----------------------------- */
function buildResolveInput() {
  const card = el('div', 'card stack');

  // 分享链接
  const field = el('div', 'field');
  field.append(el('div', 'field-label', '分享链接'));
  const textarea = el('textarea', 'textarea');
  textarea.rows = 3;
  textarea.id = 'rs-link';
  textarea.placeholder = '粘贴夸克 / UC / 百度 / 迅雷 / 139 / 123 / 115 / 蓝奏云 / 光鸭 分享链接，或整段分享文案';
  textarea.value = resolveState.link;
  textarea.addEventListener('input', () => {
    resolveState.link = textarea.value;
    detectKindSoon();
  });
  textarea.addEventListener('keydown', (event) => {
    if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
      event.preventDefault();
      doParse();
    }
  });
  field.append(textarea);
  card.append(field);

  // 网盘徽标 + 粘贴 / 清空
  const kindRow = el('div', 'row kind-row');
  const kindBadge = el('span', 'chip chip-outline', '未识别');
  kindBadge.id = 'rs-kind';
  kindRow.append(kindBadge, el('span', 'spacer'));

  const pasteBtn = button('粘贴', 'btn btn-ghost btn-sm', async () => {
    try {
      const text = await navigator.clipboard.readText();
      if (!text) {
        toast('剪贴板是空的', 'info');
        return;
      }
      resolveState.link = text;
      textarea.value = text;
      detectKindNow();
      textarea.focus();
    } catch (err) {
      toast('读取剪贴板失败：' + errorText(err), 'error');
    }
  });
  const clearBtn = button('清空', 'btn btn-ghost btn-sm', () => {
    resolveState.link = '';
    resolveState.kind = '';
    resolveState.githubHint = false;
    resolveState.kindUrl = '';
    textarea.value = '';
    updateKindUi();
    textarea.focus();
  });
  kindRow.append(pasteBtn, clearBtn);
  card.append(kindRow);

  // 解析按钮
  const parseBtn = button(resolveState.loading ? '' : '解析文件', 'btn btn-block');
  parseBtn.id = 'rs-parse';
  if (resolveState.loading) {
    parseBtn.disabled = true;
    parseBtn.classList.add('is-busy');
    parseBtn.innerHTML = '<span class="spinner"></span>解析中…';
  } else {
    parseBtn.addEventListener('click', doParse);
  }
  card.append(parseBtn);

  if (resolveState.error) card.append(el('div', 'err', resolveState.error));

  // 首次渲染后同步徽标 / Cookie 提示（元素已在 DOM 中）
  window.requestAnimationFrame(() => {
    updateKindUi();
    if (!resolveState.kind && currentShareUrl()) detectKindNow();
  });

  return card;
}

function buildResolveTips() {
  const tips = el('div', 'hint');
  tips.innerHTML =
    '支持：夸克 / UC / 百度 / 迅雷 / 139 / 123 / 115 / 蓝奏云 / 光鸭云盘，以及 GitHub 文件直链、B站 / AcFun / 抖音 / 快手 / 微博 / 小红书 / Pixiv 视频与图集。<br />' +
    '提示：解析失败多半是 Cookie 失效，重新登录网盘复制 Cookie 再试；Ctrl + Enter 可直接解析。';
  return tips;
}

let kindTimer = 0;
function detectKindSoon() {
  clearTimeout(kindTimer);
  kindTimer = window.setTimeout(detectKindNow, 350);
}

/** 输入变化后识别网盘类型（pan_kind），只刷新徽标与提示，不重绘整页（避免打断输入） */
async function detectKindNow() {
  const url = currentShareUrl();
  if (!url) {
    resolveState.kind = '';
    resolveState.githubHint = false;
    resolveState.kindUrl = '';
    updateKindUi();
    return;
  }
  if (url === resolveState.kindUrl) {
    updateKindUi();
    return;
  }
  resolveState.kindUrl = url;
  const requestedUrl = url;
  try {
    const kind = await invoke('pan_kind', { shareUrl: url });
    if (requestedUrl !== resolveState.kindUrl) return; // 输入已变，丢弃旧结果
    resolveState.kind = kind ? String(kind) : '';
    resolveState.githubHint = !kind && /github\.com|raw\.githubusercontent\.com/i.test(url);
  } catch (err) {
    console.warn('[Yunx] pan_kind 失败：' + errorText(err));
    resolveState.kind = '';
    resolveState.githubHint = false;
  }
  updateKindUi();
}

function updateKindUi() {
  const badge = document.getElementById('rs-kind');
  if (badge) {
    const url = currentShareUrl();
    let label = '未识别';
    let className = 'chip chip-outline';
    if (resolveState.kind) {
      label = resolveState.kind;
      className = 'chip chip-primary';
    } else if (resolveState.githubHint) {
      label = 'GitHub 直链';
      className = 'chip chip-primary';
    } else if (url) {
      label = '不支持的链接';
      className = 'chip chip-outline';
    }
    badge.textContent = label;
    badge.className = className;
  }
}

/* ----------------------------- 8.2 解析动作 ----------------------------- */
async function doParse() {
  const url = currentShareUrl();
  if (!url) {
    resolveState.error = '请先粘贴分享链接';
    repaintResolve();
    toast('请先粘贴分享链接', 'error');
    return;
  }

  resolveState.loading = true;
  resolveState.error = '';
  resolveState.mode = 'input';
  resolveState.dirError = '';
  repaintResolve();

  try {
    const kind = await invoke('pan_kind', { shareUrl: url });
    resolveState.kind = kind ? String(kind) : '';

    if (!kind) {
      // 非网盘分享：GitHub 直链走 github_parse + download
      if (/github\.com|raw\.githubusercontent\.com/i.test(url)) {
        const parsed = await invoke('github_parse', { url });
        resolveState.ghFile = {
          url: String((parsed && parsed.url) || url),
          file_name: String((parsed && parsed.file_name) || 'github-file'),
        };
        resolveState.githubHint = true;
        resolveState.loading = false;
        resolveState.mode = 'github';
        repaintResolve();
        toast('已识别为 GitHub 文件直链', 'success');
        return;
      }
      // 视频平台：bilibili/acfun/抖音/快手/微博/小红书/Pixiv
      let vkind = null;
      try { vkind = await invoke('video_kind', { url }); } catch (_) { vkind = null; }
      if (vkind) {
        const info = await invoke('video_parse', { url, cookie: '' });
        resolveState.video = info;
        resolveState.loading = false;
        resolveState.mode = 'video';
        repaintResolve();
        toast('已识别为 ' + vkind + ' 内容', 'success');
        return;
      }
      throw new Error('无法识别的链接（支持夸克 / UC / 百度 / 迅雷 / 139 / 123 / 115 / 蓝奏云 / 光鸭 / 视频平台，以及 GitHub 文件直链）');
    }

    const cookie = '';

    const files = await invoke('pan_list', { shareUrl: url, cookie, pdirFid: '0' });
    resolveState.files = Array.isArray(files) ? files : [];
    resolveState.stack = [];
    resolveState.loading = false;
    resolveState.mode = 'browse';
    repaintResolve();
    toast('解析成功，共 ' + resolveState.files.length + ' 项', 'success');
  } catch (err) {
    resolveState.loading = false;
    resolveState.mode = 'input';
    resolveState.error = errorText(err);
    repaintResolve();
    toast('解析失败：' + resolveState.error, 'error', 4000);
  }
}

/** 拉取当前目录文件列表（进入子目录 / 返回上级 / 面包屑跳转都走这里） */
async function fetchDir() {
  const url = currentShareUrl();
  resolveState.dirLoading = true;
  resolveState.dirError = '';
  repaintResolve();
  try {
    const files = await invoke('pan_list', {
      shareUrl: url,
      cookie: '',
      pdirFid: currentDirFid(),
    });
    resolveState.files = Array.isArray(files) ? files : [];
  } catch (err) {
    resolveState.dirError = errorText(err);
    toast('读取目录失败：' + resolveState.dirError, 'error', 4000);
  } finally {
    resolveState.dirLoading = false;
    repaintResolve();
  }
}

function enterDir(file) {
  resolveState.stack.push({ fid: String(file.fid), name: String(file.file_name || '未命名') });
  fetchDir();
}

function goUpDir() {
  if (!resolveState.stack.length) return;
  resolveState.stack.pop();
  fetchDir();
}

function goRootDir() {
  resolveState.stack = [];
  fetchDir();
}

function goCrumb(index) {
  resolveState.stack = resolveState.stack.slice(0, index + 1);
  fetchDir();
}

function backToInput() {
  resolveState.mode = 'input';
  resolveState.files = [];
  resolveState.stack = [];
  resolveState.dirError = '';
  resolveState.error = '';
  repaintResolve();
}

/* ----------------------------- 8.3b 视频视图 ----------------------------- */
function buildVideoView() {
  const info = resolveState.video || {};
  const frag = document.createDocumentFragment();

  const head = el('div', 'browse-head');
  const backBtn = button('', 'icon-btn', backToInput);
  backBtn.title = '返回解析';
  backBtn.innerHTML = icon('chevronLeft');
  const titleBox = el('div', 'grow');
  titleBox.append(el('div', 'browse-title', String(info.title || '视频/图集')));
  titleBox.append(el('div', 'browse-sub', (info.platform_label || info.platform || '') + (info.author ? ' · ' + info.author : '')));
  head.append(backBtn, titleBox);
  frag.append(head);

  if (info.cover) {
    const cover = el('div', 'card');
    cover.style.padding = '0';
    cover.style.overflow = 'hidden';
    const img = document.createElement('img');
    img.src = String(info.cover);
    img.style.width = '100%';
    img.style.display = 'block';
    img.referrerPolicy = 'no-referrer';
    img.addEventListener('error', () => cover.remove());
    cover.append(img);
    frag.append(cover);
  }

  const streams = Array.isArray(info.streams) ? info.streams : [];
  if (streams.length) {
    const list = el('div', 'list list-enter');
    streams.forEach((stream) => {
      const row = el('div', 'list-row file-row');
      const iconBox = el('div', 'file-icon');
      iconBox.innerHTML = icon('file');
      row.append(iconBox);
      const main = el('div', 'list-row-main');
      main.append(el('div', 'list-row-title', String(stream.label || '默认')));
      main.append(el('div', 'list-row-sub', String(stream.kind || 'mp4').toUpperCase()));
      row.append(main);
      const actions = el('div', 'file-actions');
      const btn = button('下载', 'btn btn-sm', async () => {
        btn.disabled = true;
        btn.textContent = '已加入';
        try {
          const ext = String(stream.kind || 'mp4') === 'hls' ? '.ts' : '.mp4';
          const name = String(info.title || 'video').replace(/[\\/:*?"<>|]/g, '_') + ext;
          await invoke('video_download', {
            url: String(stream.url),
            fileName: name,
            headers: Array.isArray(stream.headers) ? stream.headers : [],
            saveDir: String((Yunx.state.settings && Yunx.state.settings.save_dir) || ''),
            engine: String((Yunx.state.settings && Yunx.state.settings.engine) || 'builtin'),
            threads: currentThreads(),
          });
          toast('已加入下载队列：' + name, 'success');
        } catch (err) {
          btn.disabled = false;
          btn.textContent = '下载';
          toast('下载失败：' + errorText(err), 'error', 4000);
        }
      });
      actions.append(btn);
      row.append(actions);
      list.append(row);
    });
    frag.append(list);
  }

  const images = Array.isArray(info.images) ? info.images : [];
  if (images.length) {
    const box = el('div', 'card stack');
    box.append(el('div', 'field-label', '图集（' + images.length + ' 张）'));
    images.forEach((src, index) => {
      const row = el('div', 'row');
      row.append(el('span', 'grow', '图片 ' + (index + 1)));
      const btn = button('下载', 'btn btn-sm btn-outline', async () => {
        btn.disabled = true;
        try {
          const name = String(info.title || 'image').replace(/[\\/:*?"<>|]/g, '_') + '_' + (index + 1) + '.jpg';
          await invoke('video_download', {
            url: String(src),
            fileName: name,
            headers: Array.isArray(info.image_headers) ? info.image_headers : [],
            saveDir: String((Yunx.state.settings && Yunx.state.settings.save_dir) || ''),
            engine: 'builtin',
            threads: 4,
          });
          toast('已加入下载队列：' + name, 'success');
        } catch (err) {
          btn.disabled = false;
          toast('下载失败：' + errorText(err), 'error', 4000);
        }
      });
      row.append(btn);
      box.append(row);
    });
    frag.append(box);
  }

  if (!streams.length && !images.length) {
    frag.append(emptyState('file', '没有可下载的内容', '该链接可能需要在浏览器中打开', button('返回解析', 'btn btn-sm', backToInput)));
  }
  return frag;
}

/* ----------------------------- 8.3 文件浏览视图 ----------------------------- */
function buildBrowseView() {
  const frag = document.createDocumentFragment();

  // 顶部：返回 + 标题 + 网盘徽标
  const head = el('div', 'browse-head');
  const backBtn = button('', 'icon-btn', backToInput);
  backBtn.title = '返回解析';
  backBtn.innerHTML = icon('chevronLeft');
  const titleBox = el('div', 'grow');
  const dirName = resolveState.stack.length
    ? resolveState.stack[resolveState.stack.length - 1].name
    : (resolveState.kind || '分享') + ' · 根目录';
  titleBox.append(el('div', 'browse-title', dirName));
  titleBox.append(el('div', 'browse-sub', (resolveState.kind || '网盘') + ' · ' + resolveState.files.length + ' 项'));
  head.append(backBtn, titleBox);
  if (resolveState.kind) head.append(el('span', 'chip chip-primary', resolveState.kind));
  frag.append(head);

  // 面包屑：根目录 / 子目录…
  const crumbs = el('div', 'crumbs');
  const rootCrumb = button('根目录', 'crumb' + (resolveState.stack.length ? '' : ' current'), () => {
    if (resolveState.stack.length) goRootDir();
  });
  rootCrumb.title = '根目录';
  crumbs.append(rootCrumb);
  resolveState.stack.forEach((item, index) => {
    crumbs.append(el('span', 'crumb-sep', '/'));
    const isLast = index === resolveState.stack.length - 1;
    const crumb = button(item.name, 'crumb' + (isLast ? ' current' : ''), () => {
      if (!isLast) goCrumb(index);
    });
    crumb.title = item.name;
    crumbs.append(crumb);
  });
  if (resolveState.stack.length) {
    const upBtn = button('', 'icon-btn crumb-up', goUpDir);
    upBtn.title = '返回上一级';
    upBtn.innerHTML = icon('arrowUp');
    crumbs.append(upBtn);
  }
  frag.append(crumbs);

  // 文件列表
  if (resolveState.dirLoading) {
    const loading = el('div', 'loading-block');
    loading.innerHTML = '<span class="spinner"></span>正在获取文件列表…';
    frag.append(loading);
  } else if (resolveState.dirError) {
    const card = el('div', 'card stack');
    card.append(el('div', 'err', '读取目录失败：' + resolveState.dirError));
    card.append(button('重试', 'btn btn-sm btn-outline', fetchDir));
    card.append(button('返回解析', 'btn btn-sm btn-ghost', backToInput));
    frag.append(card);
  } else if (!resolveState.files.length) {
    frag.append(
      emptyState(
        'folder',
        '这个文件夹是空的',
        resolveState.stack.length ? '点右上角 ↑ 返回上一级看看' : '换一个分享链接试试',
        button(resolveState.stack.length ? '返回上一级' : '重新解析', 'btn btn-sm', resolveState.stack.length ? goUpDir : backToInput)
      )
    );
  } else {
    const list = el('div', 'list list-enter');
    list.id = 'rs-list';
    resolveState.files.forEach((file, index) => list.append(buildFileRow(file, index)));
    frag.append(list);
  }

  return frag;
}

function buildFileRow(file, index) {
  const isDir = !!file.dir;
  const fileName = String(file.file_name || '未命名');
  const row = el('div', 'list-row file-row');
  row.dataset.fileName = fileName;
  row.dataset.index = String(index);

  const iconBox = el('div', 'file-icon' + (isDir ? ' folder' : ''));
  iconBox.innerHTML = icon(isDir ? 'folder' : 'file');
  row.append(iconBox);

  const main = el('div', 'list-row-main');
  const title = el('div', 'list-row-title', fileName);
  title.title = fileName;
  main.append(title);
  if (!isDir) main.append(el('div', 'list-row-sub', fmtSize(file.size)));

  const progress = el('div', 'file-progress');
  progress.hidden = true;
  progress.innerHTML =
    '<div class="progress"><div class="fill"></div></div>' +
    '<div class="progress-meta"><span class="p-text">等待开始</span><span class="p-pct"></span></div>';
  main.append(progress);

  const errEl = el('div', 'err');
  errEl.hidden = true;
  main.append(errEl);
  row.append(main);

  const actions = el('div', 'file-actions');
  if (isDir) {
    const enterBtn = button('进入', 'btn btn-sm btn-outline', (event) => {
      event.stopPropagation();
      enterDir(file);
    });
    actions.append(enterBtn);
    row.classList.add('clickable');
    row.addEventListener('click', () => enterDir(file));
  } else {
    const downloadBtn = button('下载', 'btn btn-sm', (event) => {
      event.stopPropagation();
      startFileDownload(file, index);
    });
    actions.append(downloadBtn);
  }
  row.append(actions);

  // 恢复进行中/刚完成任务的进度显示（切页再回来不丢状态）
  if (!isDir && dlJobs.has(fileName)) paintJob(fileName);
  return row;
}

/* ----------------------------- 8.4 下载与进度 ----------------------------- */
function findFileRow(fileName) {
  const list = document.getElementById('rs-list');
  if (!list) return null;
  const rows = $$('.file-row', list);
  for (const row of rows) {
    if (row.dataset.fileName === fileName) return row;
  }
  return null;
}

/** 把 dlJobs 里的状态画到文件行上（无 job 时恢复成普通「下载」行） */
function paintJob(fileName) {
  const row = findFileRow(fileName);
  if (!row) return;
  const job = dlJobs.get(fileName);
  const progress = $('.file-progress', row);
  const fill = progress ? $('.fill', progress) : null;
  const textEl = progress ? $('.p-text', progress) : null;
  const pctEl = progress ? $('.p-pct', progress) : null;
  const btn = $('.file-actions button', row);
  const errEl = $('.err', row);

  if (!job) {
    if (progress) progress.hidden = true;
    if (fill) {
      fill.style.width = '0%';
      fill.classList.remove('is-done', 'is-error');
    }
    if (errEl) {
      errEl.hidden = true;
      errEl.textContent = '';
    }
    row.classList.remove('is-done');
    if (btn) {
      btn.disabled = false;
      btn.textContent = '下载';
      btn.classList.remove('is-busy');
    }
    return;
  }

  if (progress) {
    progress.hidden = false;
    const total = num(job.total);
    const percent = job.done ? 100 : total > 0 ? Math.min(100, (num(job.downloaded) * 100) / total) : 0;
    if (fill) {
      fill.style.width = percent.toFixed(1) + '%';
      fill.classList.toggle('is-done', !!job.done);
      fill.classList.toggle('is-error', !!job.error);
    }
    if (textEl) {
      if (job.error) textEl.textContent = job.error;
      else if (job.done) textEl.textContent = '已保存到 ' + (job.path || '下载目录');
      else if (total > 0) textEl.textContent = fmtSize(job.downloaded) + ' / ' + fmtSize(total);
      else textEl.textContent = fmtSize(job.downloaded);
    }
    if (pctEl) pctEl.textContent = job.error ? '' : percent.toFixed(1) + '%';
  }
  if (errEl) {
    errEl.hidden = true;
    errEl.textContent = '';
  }
  row.classList.toggle('is-done', !!job.done);
  if (btn) {
    btn.disabled = !!job.active || !!job.done;
    btn.textContent = job.active ? '下载中…' : job.done ? '已完成' : job.error ? '重试' : '下载';
    btn.classList.toggle('is-busy', !!job.active);
  }
}

/** task-updated 事件：把任务管理器的下载进度同步到解析页对应文件行 */
function syncJobFromTask(task) {
  const name = String(task.name || '');
  const job = dlJobs.get(name);
  if (!job) return;
  job.downloaded = num(task.downloaded);
  if (num(task.total) > 0) job.total = num(task.total);
  const st = String(task.status || '');
  if (st === 'done') {
    job.active = false;
    job.done = true;
    job.path = String(task.save_path || job.path);
    job.downloaded = job.total || job.downloaded;
    paintJob(name);
    toast('已保存到 ' + (job.path || '下载目录'), 'success', 4200);
    window.setTimeout(() => {
      if (dlJobs.get(name) === job) {
        dlJobs.delete(name);
        if (findFileRow(name)) paintJob(name);
      }
    }, 2200);
  } else if (st === 'failed' || st === 'error') {
    job.active = false;
    job.error = String(task.error || '下载失败');
    paintJob(name);
    window.setTimeout(() => {
      if (dlJobs.get(name) === job) {
        dlJobs.delete(name);
        if (findFileRow(name)) paintJob(name);
      }
    }, 6000);
  } else if (st === 'paused') {
    job.active = false;
    paintJob(name);
  } else {
    job.active = true;
    paintJob(name);
  }
}

/** 全局 download-progress 事件入口：更新对应文件行的进度条 */
function onDownloadProgress(payload) {
  const fileName = String(payload.file_name || '');
  if (!fileName) return;
  const job = dlJobs.get(fileName);
  if (!job || !job.active) return;
  job.downloaded = num(payload.downloaded);
  if (payload.total !== undefined && payload.total !== null) job.total = num(payload.total);
  paintJob(fileName);
}

/**
 * 「获取下载链接」进度对话框：loading → 成功确认 / 失败重试（夸克转存失败可改用免转存）。
 * 返回 { url, name, size, noSave } 或 null（取消）。
 */
function prepareLinkDialog(file, index) {
  return new Promise((resolve) => {
    const fileName = String(file.file_name || '');
    const overlay = el('div', 'dialog-overlay');
    const box = el('div', 'dialog');
    box.append(el('div', 'dialog-title', '获取下载链接'));
    const body = el('div', 'dialog-body stack');
    const status = el('div', 'fetch-status');
    const detail = el('div', 'hint');
    const err = el('div', 'err');
    err.hidden = true;
    body.append(status, detail, err);
    box.append(body);
    const actions = el('div', 'dialog-actions');
    box.append(actions);
    overlay.append(box);
    document.body.append(overlay);

    const close = (value) => {
      overlay.classList.add('dialog-leaving');
      window.setTimeout(() => {
        overlay.remove();
        resolve(value);
      }, 180);
    };
    const showLoading = () => {
      actions.replaceChildren(button('取消', 'btn btn-ghost', () => close(null)));
      status.textContent = '正在获取下载链接…';
      status.classList.add('loading');
      detail.textContent = fileName + (file.size ? ' · ' + fmtSize(file.size) : '');
      err.hidden = true;
    };
    const showReady = (result) => {
      actions.replaceChildren();
      status.textContent = '已获取下载链接' + (result.noSave ? '（免转存）' : '');
      status.classList.remove('loading');
      detail.textContent = (result.name || fileName) + (result.size ? ' · ' + fmtSize(result.size) : '');
      err.hidden = true;
      actions.append(
        button('取消', 'btn btn-ghost', () => close(null)),
        button('开始下载', 'btn', () => close(result))
      );
    };
    const showError = (message, canRetryNoSave) => {
      actions.replaceChildren();
      status.textContent = '获取下载链接失败';
      status.classList.remove('loading');
      err.hidden = false;
      err.textContent = message;
      actions.append(button('取消', 'btn btn-ghost', () => close(null)));
      if (canRetryNoSave) {
        actions.append(button('改用免转存下载', 'btn btn-outline', () => runFetch(true)));
      }
      actions.append(button('重试', 'btn', () => runFetch(false)));
    };

    let forceNoSave = false;
    async function runFetch(noSave) {
      forceNoSave = noSave;
      showLoading();
      try {
        const result = await invoke('pan_prepare_link', {
          shareUrl: currentShareUrl(),
          cookie: '',
          pdirFid: currentDirFid(),
          fileIndex: index,
          forceNoSave,
        });
        showReady(result || {});
      } catch (e) {
        // 后端失败时可能返回 JSON 字符串 { message, canRetryNoSave }
        let message = errorText(e);
        let canRetryNoSave = false;
        try {
          const parsed = JSON.parse(String(e));
          if (parsed && parsed.message) message = String(parsed.message);
          if (parsed && parsed.canRetryNoSave) canRetryNoSave = true;
        } catch (_) {}
        showError(message, canRetryNoSave && !forceNoSave);
      }
    }
    runFetch(false);
  });
}

/** 下载单个分享文件：先取链（进度对话框）→ 创建下载任务（下载页可见） */
async function startFileDownload(file, index) {
  const fileName = String(file.file_name || '');
  const existing = dlJobs.get(fileName);
  if (existing && existing.active) return;

  const prepared = await prepareLinkDialog(file, index);
  if (!prepared || !prepared.url) return;

  const job = {
    active: true,
    done: false,
    error: '',
    downloaded: 0,
    total: num(prepared.size !== undefined ? prepared.size : file.size),
    path: '',
  };
  dlJobs.set(fileName, job);
  paintJob(fileName);

  try {
    const savePath = String(setting('save_dir', '') || '');
    // 交给任务管理器：下载页可见、可暂停/继续/重试，进度经 task-updated 事件回到行内
    await invoke('task_add', {
      url: prepared.url,
      fileName,
      headers: [],
      saveDir: savePath,
      engine: String(setting('engine', 'builtin') || 'builtin'),
      threads: currentThreads(),
    });
  } catch (err) {
    job.active = false;
    job.error = errorText(err);
    paintJob(fileName);
    toast('加入下载失败：' + job.error, 'error', 5000);
  }
}

/* ----------------------------- 8.5 GitHub 直链视图 ----------------------------- */
function buildGithubView() {
  const frag = document.createDocumentFragment();
  const file = resolveState.ghFile || { url: '', file_name: 'unknown' };

  const head = el('div', 'browse-head');
  const backBtn = button('', 'icon-btn', backToInput);
  backBtn.title = '返回解析';
  backBtn.innerHTML = icon('chevronLeft');
  const titleBox = el('div', 'grow');
  titleBox.append(el('div', 'browse-title', 'GitHub 文件'));
  titleBox.append(el('div', 'browse-sub', file.file_name || ''));
  head.append(backBtn, titleBox, el('span', 'chip chip-primary', 'GitHub'));
  frag.append(head);

  const card = el('div', 'card stack');
  const fileRow = el('div', 'row');
  const iconBox = el('div', 'file-icon');
  iconBox.innerHTML = icon('file');
  const main = el('div', 'grow');
  const nameEl = el('div', 'list-row-title', file.file_name || 'github-file');
  nameEl.title = file.file_name || '';
  main.append(nameEl, el('div', 'hint', 'GitHub 直链由后端解析后下载到本地'));
  fileRow.append(iconBox, main);
  const downloadBtn = button('下载', 'btn btn-sm', () => startGithubDownload());
  fileRow.append(downloadBtn);
  card.append(fileRow);

  const progress = el('div', 'file-progress');
  progress.hidden = true;
  progress.innerHTML =
    '<div class="progress"><div class="fill"></div></div>' +
    '<div class="progress-meta"><span class="p-text">准备下载</span><span class="p-pct"></span></div>';
  card.append(progress);

  const errEl = el('div', 'err');
  errEl.hidden = true;
  card.append(errEl);
  frag.append(card);

  resolveState.ghEls = {
    btn: downloadBtn,
    progress,
    fill: $('.fill', progress),
    textEl: $('.p-text', progress),
    pctEl: $('.p-pct', progress),
    errEl,
  };
  return frag;
}

async function startGithubDownload() {
  const file = resolveState.ghFile;
  const els = resolveState.ghEls;
  if (!file || !els || els.btn.disabled) return;

  const fileName = file.file_name || 'github-file';
  els.btn.disabled = true;
  els.btn.classList.add('is-busy');
  els.btn.innerHTML = '<span class="spinner"></span>下载中…';
  els.progress.hidden = false;
  els.errEl.hidden = true;
  els.fill.style.width = '0%';
  els.fill.classList.remove('is-done', 'is-error');
  els.textEl.textContent = '准备下载…';
  els.pctEl.textContent = '';

  let stopListening = () => {};
  try {
    stopListening = await listen('download-progress', (event) => {
      const payload = (event && event.payload) || {};
      if (String(payload.file_name || '') !== fileName) return;
      const total = num(payload.total);
      const downloaded = num(payload.downloaded);
      const percent = total > 0 ? Math.min(100, (downloaded * 100) / total) : 0;
      els.fill.style.width = percent.toFixed(1) + '%';
      els.textEl.textContent = total > 0 ? fmtSize(downloaded) + ' / ' + fmtSize(total) : fmtSize(downloaded);
      els.pctEl.textContent = total > 0 ? percent.toFixed(1) + '%' : '';
    });

    const saved = await invoke('download', { url: file.url, fileName, headers: [] });
    els.fill.style.width = '100%';
    els.fill.classList.add('is-done');
    els.textEl.textContent = '已保存到 ' + (saved || '下载目录');
    els.pctEl.textContent = '100%';
    els.btn.textContent = '已完成';
    els.btn.classList.remove('is-busy');
    toast('已保存到 ' + (saved || '下载目录'), 'success', 4200);
  } catch (err) {
    els.errEl.hidden = false;
    els.errEl.textContent = errorText(err);
    els.progress.hidden = true;
    els.btn.disabled = false;
    els.btn.classList.remove('is-busy');
    els.btn.textContent = '重试';
    toast('下载失败：' + errorText(err), 'error', 5000);
  } finally {
    try {
      stopListening();
    } catch (_) {
      /* 忽略取消监听异常 */
    }
  }
}

/* ============================== 9. 下载页 ============================== */
const downloadState = {
  tasks: [],
  loading: false,
  error: '',
  host: null,
};

/* 后端 Task 字段风格未完全统一（snake_case / camelCase 都兼容） */
function taskField(task, ...keys) {
  if (!task) return undefined;
  for (const key of keys) {
    if (task[key] !== undefined && task[key] !== null) return task[key];
  }
  return undefined;
}

const taskId = (task) => String(taskField(task, 'id') ?? '');
const taskStatus = (task) => String(taskField(task, 'status') || '');
const taskName = (task) => String(taskField(task, 'name', 'file_name', 'fileName') || '未命名任务');
const taskSavePath = (task) => String(taskField(task, 'save_path', 'savePath', 'path') || '');
const taskTotal = (task) => num(taskField(task, 'total', 'total_size', 'totalSize'));
const taskDownloaded = (task) => num(taskField(task, 'downloaded', 'downloaded_size', 'downloadedSize'));
const taskSpeed = (task) => num(taskField(task, 'speed', 'speed_bps', 'speedBps'));
const taskError = (task) => String(taskField(task, 'error', 'error_msg', 'errorMessage') || '');
const taskEngine = (task) => String(taskField(task, 'engine') || '');
const taskCreated = (task) => taskField(task, 'created_at', 'createdAt');

const ENGINE_LABELS = {
  builtin: '内置引擎',
  aria2: 'aria2',
  gopeed: 'Gopeed',
};

function renderDownload(host) {
  downloadState.host = host;
  buildDownload(host);
  loadTasks(true);
}

function repaintDownload() {
  const host = downloadState.host;
  if (!host || !host.isConnected) return;
  buildDownload(host);
}

let downloadRepaintRaf = 0;
function scheduleDownloadRepaint() {
  if (downloadRepaintRaf) return;
  downloadRepaintRaf = window.requestAnimationFrame(() => {
    downloadRepaintRaf = 0;
    repaintDownload();
  });
}

async function loadTasks(notifyError = false) {
  if (downloadState.loading) return;
  downloadState.loading = true;
  try {
    const tasks = await invoke('task_list');
    downloadState.tasks = Array.isArray(tasks) ? tasks : [];
    downloadState.error = '';
  } catch (err) {
    downloadState.error = errorText(err);
    if (notifyError) toast('读取下载任务失败：' + downloadState.error, 'error', 4000);
  } finally {
    downloadState.loading = false;
    repaintDownload();
  }
}

function buildDownload(host) {
  host.replaceChildren();
  const refreshBtn = button('', 'icon-btn', () => loadTasks(true));
  refreshBtn.title = '刷新任务列表';
  refreshBtn.innerHTML = icon('refresh');
  if (downloadState.loading) refreshBtn.disabled = true;

  const ongoing = downloadState.tasks.filter((task) => ACTIVE_STATUSES.has(taskStatus(task)));
  const subtitle = downloadState.tasks.length
    ? (ongoing.length ? ongoing.length + ' 个进行中 · 共 ' + downloadState.tasks.length + ' 个任务' : '共 ' + downloadState.tasks.length + ' 个任务')
    : '下载任务会显示在这里';
  host.append(buildPageHead('下载', subtitle, refreshBtn));

  if (downloadState.loading && !downloadState.tasks.length) {
    const loading = el('div', 'loading-block');
    loading.innerHTML = '<span class="spinner"></span>正在读取下载任务…';
    host.append(loading);
    return;
  }

  if (downloadState.error && !downloadState.tasks.length) {
    const card = el('div', 'card stack');
    card.append(el('div', 'err', '读取下载任务失败：' + downloadState.error));
    card.append(button('重试', 'btn btn-sm btn-outline', () => loadTasks(true)));
    host.append(card);
    return;
  }

  if (!downloadState.tasks.length) {
    host.append(
      emptyState(
        'download',
        '暂无下载任务',
        '去解析页粘贴分享链接，解析后点击文件即可开始下载',
        button('去解析', 'btn btn-sm', () => router.go('resolve'))
      )
    );
    return;
  }

  const finished = downloadState.tasks.filter((task) => !ACTIVE_STATUSES.has(taskStatus(task)));
  const wrap = el('div', 'stack');
  if (ongoing.length) {
    wrap.append(el('div', 'section-title', '进行中 · ' + ongoing.length));
    ongoing.forEach((task) => wrap.append(buildTaskCard(task)));
  }
  if (finished.length) {
    wrap.append(el('div', 'section-title', '已结束 · ' + finished.length));
    finished.forEach((task) => wrap.append(buildTaskCard(task)));
  }
  host.append(wrap);
}

/** 任务状态徽标 */
function statusBadge(status) {
  return el('span', 'badge ' + (STATUS_BADGE[status] || ''), STATUS_TEXT[status] || status || '未知');
}

function buildTaskCard(task) {
  const status = taskStatus(task);
  const total = taskTotal(task);
  const downloaded = taskDownloaded(task);
  const percent = total > 0 ? Math.min(100, (downloaded * 100) / total) : status === 'done' ? 100 : 0;

  const card = el('div', 'task-card');
  card.dataset.taskId = taskId(task);
  card.append(el('div', 'task-name', taskName(task)));

  // 状态行：徽标 + 速度 + 引擎 + 创建时间
  const meta = el('div', 'task-meta');
  meta.append(statusBadge(status));
  if (status === 'running' && taskSpeed(task) > 0) meta.append(el('span', 'task-meta-muted', fmtSpeed(taskSpeed(task))));
  if (taskEngine(task)) meta.append(el('span', 'task-meta-muted', ENGINE_LABELS[taskEngine(task)] || taskEngine(task)));
  const created = relTime(taskCreated(task));
  if (created) meta.append(el('span', 'task-meta-muted', created));
  card.append(meta);

  // 进度条（进行中 / 暂停 / 完成都展示）
  const showProgress = ['queued', 'running', 'paused', 'done'].includes(status) || total > 0 || downloaded > 0;
  if (showProgress) {
    const progress = el('div', 'progress');
    const fill = el('div', 'fill' + (status === 'done' ? ' is-done' : status === 'error' ? ' is-error' : ''));
    fill.style.width = percent.toFixed(1) + '%';
    progress.append(fill);
    card.append(progress);

    const metaRow = el('div', 'progress-meta');
    metaRow.append(el('span', null, total > 0 ? fmtSize(downloaded) + ' / ' + fmtSize(total) : fmtSize(downloaded)));
    metaRow.append(el('span', null, total > 0 ? percent.toFixed(1) + '%' : status === 'done' ? '100%' : ''));
    card.append(metaRow);
  }

  // 保存路径（完成 / 暂停 / 失败时展示）
  const savePath = taskSavePath(task);
  if (savePath && (status === 'done' || status === 'paused' || status === 'error')) {
    const pathRow = el('div', 'task-path');
    pathRow.innerHTML = icon('folder') + '<span class="mono">' + esc(savePath) + '</span>';
    card.append(pathRow);
  }

  // 失败原因
  if (status === 'error') {
    const message = taskError(task);
    if (message) card.append(el('div', 'err', message));
  }

  // 操作按钮（按状态区分）
  const actions = el('div', 'task-actions');
  if (status === 'running' || status === 'queued') {
    if (status === 'running') actions.append(button('暂停', 'btn btn-xs btn-outline', () => runTaskAction(task, 'pause')));
    actions.append(button('取消', 'btn btn-xs btn-ghost', () => runTaskAction(task, 'cancel')));
  } else if (status === 'paused') {
    actions.append(button('继续', 'btn btn-xs', () => runTaskAction(task, 'resume')));
    actions.append(button('取消', 'btn btn-xs btn-ghost', () => runTaskAction(task, 'cancel')));
  } else if (status === 'error') {
    actions.append(button('重试', 'btn btn-xs btn-outline', () => runTaskAction(task, 'retry')));
    actions.append(button('删除', 'btn btn-xs btn-ghost', () => removeTask(task)));
  } else {
    actions.append(button('删除', 'btn btn-xs btn-ghost', () => removeTask(task)));
  }
  card.append(actions);
  return card;
}

const TASK_ACTIONS = {
  pause: { command: 'task_pause', done: '已暂停' },
  resume: { command: 'task_resume', done: '已继续' },
  cancel: { command: 'task_cancel', done: '已取消' },
  retry: { command: 'task_retry', done: '已重新开始' },
};

async function runTaskAction(task, action) {
  const config = TASK_ACTIONS[action];
  if (!config) return;
  try {
    await invoke(config.command, { id: taskField(task, 'id') });
    toast(config.done + '：' + taskName(task), 'success');
    await loadTasks(false);
  } catch (err) {
    toast('操作失败：' + errorText(err), 'error', 4000);
  }
}

async function removeTask(task) {
  const confirmed = await dialog({
    title: '删除任务',
    body:
      '<p>确定删除任务「' + esc(taskName(task)) + '」吗？</p>' +
      '<p>本地已下载的文件不会被删除。</p>',
    confirmText: '删除',
    danger: true,
  });
  if (!confirmed) return;
  try {
    await invoke('task_remove', { id: taskField(task, 'id'), deleteLocal: false });
    toast('已删除任务', 'success');
    await loadTasks(false);
  } catch (err) {
    toast('删除失败：' + errorText(err), 'error', 4000);
  }
}

/** task-updated 事件：更新内存里的任务并刷新列表（完成时轻提示） */
function upsertTask(task) {
  if (!task || task.id === undefined || task.id === null) return;
  const id = taskId(task);
  const index = downloadState.tasks.findIndex((item) => taskId(item) === id);
  const previousStatus = index >= 0 ? taskStatus(downloadState.tasks[index]) : '';
  const incomingStatus = taskStatus(task);

  if (index >= 0) downloadState.tasks[index] = { ...downloadState.tasks[index], ...task };
  else downloadState.tasks.unshift(task);

  if (previousStatus !== 'done' && incomingStatus === 'done') toast('下载完成：' + taskName(task), 'success');
  scheduleDownloadRepaint();
}

/* ------------------------------ 10. 启动 ------------------------------ */
/** 对外契约：其他页面模块（src/pages/*.js）只依赖 window.Yunx */
const Yunx = {
  invoke,
  listen,
  openUrl,
  router,
  ui: {
    toast,
    dialog,
    confirm: confirmDialog,
    prompt: promptDialog,
  },
  state,
  applyTheme,
  setSetting,
  setting,
  fmtSize,
  fmtSpeed,
  escapeHtml: esc,
};

window.Yunx = Yunx;

async function boot() {
  // 恢复上次保存的 Cookie（解析页会用到）
  resolveState.cookie = readStoredCookie();

  initTitleBar();
  initRail();
  await loadSettings();
  await initGlobalEvents();

  router.register('resolve', renderResolve);
  router.register('download', renderDownload);

  // 后端自检：ping 失败只记日志，不影响界面
  try {
    await invoke('ping');
  } catch (err) {
    console.warn('[Yunx] ping 失败：' + errorText(err));
  }
}

try {
  await boot();

  // 加载其他 agent 负责的页面模块（cloud / settings / about），它们会自行注册到路由。
  // 某个文件缺失/语法错误时只记日志，不影响解析页与下载页启动。
  try {
    await import('./pages/cloud.js');
  } catch (err) {
    console.error('[Yunx] 页面模块加载失败：./pages/cloud.js', err);
  }
  try {
    await import('./pages/settings.js');
  } catch (err) {
    console.error('[Yunx] 页面模块加载失败：./pages/settings.js', err);
  }
  try {
    await import('./pages/about.js');
  } catch (err) {
    console.error('[Yunx] 页面模块加载失败：./pages/about.js', err);
  }

  await router.go('resolve');
} catch (err) {
  console.error('[Yunx] 启动失败', err);
  const pageEl = document.getElementById('page');
  if (pageEl) pageEl.append(errorCard('应用启动失败：' + errorText(err)));
  toast('应用启动失败：' + errorText(err), 'error', 6000);
}
