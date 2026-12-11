/*
 * 云盘页（原生 ES module，无框架无构建）
 *
 * 交互参考原版 Compose 的 CloudScreen：顶部选网盘 → 浏览个人盘 → 面包屑返回。
 * 与后端契约见 docs/api-contract.md：
 *   cloud_platforms / cloud_list / cloud_download / cloud_delete / cloud_rename
 *
 * 只依赖 app.js 暴露的全局能力（本文件不重复定义）：
 *   window.Yunx.invoke(name, args)            Tauri command 调用
 *   window.Yunx.router.register(name, render) 页面注册
 *   window.Yunx.ui.toast(msg, type)           轻提示
 *   window.Yunx.ui.dialog / ui.prompt        确认框 / 输入框
 *   window.Yunx.state.settings               全局设置（引擎 / 线程数 / 保存目录）
 *   window.Yunx.fmtSize                      文件大小格式化
 */
'use strict';

/* ===================== 常量 ===================== */
/* 个人盘根目录 token：cloud-porter 约定 "" / "0" / "/" 都会归一为根，前端统一传 "0" */
const ROOT_TOKEN = '0';

/* pan189（天翼 189）个人盘目录浏览尚未接入，先禁用入口 */
const BROWSE_UNSUPPORTED = new Set(['pan189']);

/* cloud_platforms 未带 label 时的中文兜底（id 与后端约定一致） */
const PLATFORM_LABELS = {
  quark: '夸克',
  uc: 'UC',
  baidu: '百度',
  c139: '天翼139',
  guangya: '光鸭',
  lanzou: '蓝奏',
  pan115: '115',
  pan123: '123',
  pan189: '天翼189',
  xunlei: '迅雷',
};

/* 静态 SVG 图标（仅静态字符串，不拼接用户数据） */
const ICON_FOLDER =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round">' +
  '<path d="M3.5 7.5a2 2 0 0 1 2-2h3.2l1.8 2h8a2 2 0 0 1 2 2v7.5a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z"/></svg>';
const ICON_FILE =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linejoin="round">' +
  '<path d="M6 3.5h7l5 5v12H6z"/><path d="M13 3.5v5h5"/></svg>';
const ICON_CLOUD =
  '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round">' +
  '<path d="M7 18.5a4.2 4.2 0 0 1-.9-8.3 5.6 5.6 0 0 1 10.8-1 3.8 3.8 0 0 1 .6 7.5"/>' +
  '<path d="M12 12.5v7"/><path d="m9.5 16.5 2.5 2.5 2.5-2.5"/></svg>';

/* ===================== 通用小工具 ===================== */
function el(tag, cls, text) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text != null) node.textContent = text;
  return node;
}

function button(label, cls, onClick) {
  const node = el('button', cls, label);
  node.type = 'button';
  if (onClick) node.addEventListener('click', onClick);
  return node;
}

function errText(err) {
  if (!err) return '未知错误';
  if (typeof err === 'string') return err;
  return err.message || String(err);
}

function toast(message, type = 'info') {
  const ui = window.Yunx && window.Yunx.ui;
  if (ui && typeof ui.toast === 'function') ui.toast(message, type);
  else console.log('[yunx:toast]', message);
}

function invoke(name, args) {
  return window.Yunx.invoke(name, args);
}

function fmtSize(n) {
  return window.Yunx.fmtSize(n);
}

/** 页头：标题 + 副标题 + 右侧动作（与 app.js 的解析/下载页保持同一结构） */
function pageHead(title, subtitle, action) {
  const head = el('div', 'page-head');
  const textBox = el('div', 'grow');
  textBox.append(el('h1', 'page-title', title));
  if (subtitle) textBox.append(el('div', 'page-sub', subtitle));
  head.append(textBox);
  if (action) head.append(action);
  return head;
}

function loadingBlock(text) {
  const box = el('div', 'loading-block');
  box.append(el('span', 'spinner'), el('span', null, text));
  return box;
}

function emptyState(title, sub, icon) {
  const box = el('div', 'empty-state');
  if (icon) {
    const iconBox = el('span', null);
    iconBox.style.cssText = 'display:inline-flex;width:42px;height:42px;opacity:.4;color:var(--variant);';
    iconBox.innerHTML = icon;
    const svg = iconBox.firstElementChild;
    if (svg) {
      svg.style.width = '100%';
      svg.style.height = '100%';
    }
    box.append(iconBox);
  }
  box.append(el('div', 'empty-title', title));
  if (sub) box.append(el('div', 'empty-sub', sub));
  return box;
}

function errorCard(message, onRetry) {
  const card = el('div', 'card stack');
  card.append(el('div', 'err', message));
  if (onRetry) {
    const actions = el('div', 'row');
    actions.append(button('重试', 'btn btn-outline btn-sm', onRetry));
    card.append(actions);
  }
  return card;
}

/** 平台信息归一：兼容后端只返回 id / logged_in（label/nickname 由 task 层拼装） */
function normalizePlatform(raw) {
  const id = String((raw && raw.id) || '');
  return {
    id,
    label: (raw && raw.label) || PLATFORM_LABELS[id] || id || '未知网盘',
    logged_in: Boolean(raw && (raw.logged_in ?? raw.loggedIn)),
    nickname: (raw && (raw.nickname || raw.nickName)) || '',
  };
}

/** 当前全局设置（app.js 启动时已加载；取不到时用默认值） */
function currentSettings() {
  const Y = window.Yunx || {};
  const settings = (Y.state && Y.state.settings) || {};
  const engine = String(settings.engine || 'builtin');
  return {
    engine: ['builtin', 'aria2', 'gopeed'].includes(engine) ? engine : 'builtin',
    threads: Number(settings.threads) > 0 ? Number(settings.threads) : 8,
    saveDir: String(settings.save_dir || ''),
  };
}

/* ===================== 页面 ===================== */
function renderCloud(host) {
  host.replaceChildren();

  const state = {
    platforms: [],
    platformsLoading: true,
    platformsError: '',
    current: null, // { id, label, logged_in, nickname }
    path: [], // 已进入的目录 [{ name, token }]
    files: [],
    filesLoading: false,
    filesError: '',
  };
  const mounted = () => host.isConnected;

  /* ---------- 页头 ---------- */
  const refreshBtn = button('刷新', 'btn btn-outline btn-sm', () => refreshAll());
  refreshBtn.title = '刷新网盘登录状态与当前目录';
  host.append(
    pageHead(
      '云盘',
      '选择已登录的网盘浏览个人盘文件；未登录的网盘请先到「设置 → 账号」完成登录。',
      refreshBtn,
    ),
  );

  /* ---------- 网盘选择 ---------- */
  const platformWrap = el('div', 'row');
  platformWrap.style.flexWrap = 'wrap';
  host.append(platformWrap);

  /* ---------- 浏览区（选中网盘后才显示） ---------- */
  const browse = el('div', 'stack');
  browse.style.display = 'none';
  host.append(browse);

  // 二级页顶部：返回列表 + 网盘名 + 登录账号
  const browseTop = el('div', 'row');
  browseTop.style.flexWrap = 'wrap';
  const backBtn = button('← 网盘列表', 'btn btn-ghost btn-sm', () => closePlatform());
  const platformTitle = el('div', null, '');
  platformTitle.style.cssText = 'font-size:16px;font-weight:600;';
  const accountHint = el('span', 'hint');
  browseTop.append(backBtn, platformTitle, el('span', 'spacer'), accountHint);
  browse.append(browseTop);

  // 面包屑 + 上一级 + 刷新当前目录
  const crumbRow = el('div', 'row');
  crumbRow.style.flexWrap = 'wrap';
  browse.append(crumbRow);

  // 列表状态（加载 / 空 / 错误）与文件列表
  const listState = el('div', null);
  const listEl = el('div', 'list');
  browse.append(listState, listEl);

  /* ===================== 渲染：网盘选择 ===================== */
  function renderPlatforms() {
    platformWrap.replaceChildren();
    if (state.platformsLoading) {
      platformWrap.append(loadingBlock('正在检测网盘登录状态…'));
      return;
    }
    if (state.platformsError) {
      const box = el('div', 'card stack');
      box.append(el('div', 'err', state.platformsError));
      const actions = el('div', 'row');
      actions.append(button('重试', 'btn btn-outline btn-sm', () => loadPlatforms()));
      box.append(actions);
      platformWrap.append(box);
      return;
    }
    if (!state.platforms.length) {
      const box = el('div', 'card stack');
      box.append(el('div', 'hint', '没有读取到网盘，点右上角「刷新」重试。'));
      platformWrap.append(box);
      return;
    }
    state.platforms.forEach((platform) => platformWrap.append(platformChip(platform)));
  }

  function platformChip(platform) {
    const active = Boolean(state.current && state.current.id === platform.id);
    const unsupported = BROWSE_UNSUPPORTED.has(platform.id);
    const chip = button(platform.label, 'chip ' + (active ? 'chip-primary' : 'chip-outline'));
    chip.style.cursor = 'pointer';
    chip.dataset.platform = platform.id;
    chip.setAttribute('aria-pressed', active ? 'true' : 'false');
    if (active) chip.style.border = '0';
    if (!platform.logged_in) chip.style.opacity = '0.72';
    chip.title = platform.logged_in
      ? `已登录${platform.nickname ? '：' + platform.nickname : ''}`
      : '未登录，请到「设置 → 账号」登录';
    // 登录状态圆点（已登录绿点 / 未登录灰点）
    const dot = el('span');
    dot.style.cssText =
      'width:6px;height:6px;border-radius:50%;flex:none;background:' +
      (platform.logged_in ? (active ? 'var(--primary)' : 'var(--success)') : 'var(--outline)') +
      ';';
    chip.prepend(dot);
    if (unsupported) chip.title += '（个人盘浏览暂未接入）';
    chip.addEventListener('click', () => pickPlatform(platform));
    return chip;
  }

  /* ===================== 渲染：浏览区 ===================== */
  function renderBrowse() {
    const hasCurrent = Boolean(state.current);
    browse.style.display = hasCurrent ? 'flex' : 'none';
    const oldEmpty = host.querySelector('.empty-state');
    if (oldEmpty) oldEmpty.remove();

    if (!hasCurrent) {
      const empty = emptyState(
        '选择一个已登录的网盘开始浏览',
        '个人盘文件会显示在这里，支持进入子文件夹、下载、重命名与删除。',
        ICON_CLOUD,
      );
      host.append(empty);
      listState.replaceChildren();
      listEl.replaceChildren();
      listEl.style.display = 'none';
      return;
    }
    platformTitle.textContent = state.current.label;
    accountHint.textContent = state.current.nickname
      ? `已登录：${state.current.nickname}`
      : '已登录';
    renderCrumb();
    renderList();
  }

  function renderCrumb() {
    crumbRow.replaceChildren();
    const up = button('↑ 上一级', 'btn btn-outline btn-xs', () => goUp());
    up.disabled = state.path.length === 0;
    crumbRow.append(up);

    const crumb = el('div', 'row grow');
    crumb.style.flexWrap = 'wrap';
    crumb.style.gap = '2px';
    crumb.append(crumbLink('根目录', () => goLevel(0)));
    state.path.forEach((segment, index) => {
      crumb.append(el('span', 'hint', '/'));
      crumb.append(crumbLink(segment.name, () => goLevel(index + 1)));
    });
    crumbRow.append(crumb);

    const reload = button('刷新', 'btn btn-ghost btn-xs', () => loadDir(currentToken()));
    reload.disabled = state.filesLoading;
    crumbRow.append(reload);
  }

  function crumbLink(label, onClick) {
    const node = button(label, 'btn btn-ghost btn-xs', onClick);
    node.style.padding = '3px 8px';
    node.style.maxWidth = '160px';
    node.style.overflow = 'hidden';
    node.style.textOverflow = 'ellipsis';
    node.style.whiteSpace = 'nowrap';
    node.title = label;
    return node;
  }

  function renderList() {
    listState.replaceChildren();
    listEl.replaceChildren();
    // 列表容器本身带边框：没有文件时隐藏，避免空列表显示成一条横线
    listEl.style.display =
      !state.filesLoading && !state.filesError && state.files.length ? 'flex' : 'none';
    if (state.filesLoading) {
      listState.append(loadingBlock('正在读取目录…'));
      return;
    }
    if (state.filesError) {
      listState.append(errorCard(state.filesError, () => loadDir(currentToken())));
      return;
    }
    if (!state.files.length) {
      listState.append(
        emptyState(
          state.path.length ? '这个文件夹是空的' : '这个网盘的根目录是空的',
          '可以返回上一级，或点「刷新」再看一次。',
        ),
      );
      return;
    }
    state.files.forEach((file) => listEl.append(fileRow(file)));
  }

  function fileRow(file) {
    const isDir = Boolean(file.dir ?? file.isdir);
    const name = file.file_name || file.fname || '(未命名)';
    const row = el('div', 'list-row');

    const iconBox = el('span');
    iconBox.style.cssText =
      'flex:none;width:20px;height:20px;display:inline-flex;color:var(--primary);opacity:.9;';
    iconBox.innerHTML = isDir ? ICON_FOLDER : ICON_FILE;
    row.append(iconBox);

    const main = el('div', 'list-row-main');
    const title = el('div', 'list-row-title', name);
    title.title = name;
    const sub = el('div', 'list-row-sub');
    const size = file.size ?? file.fsize;
    sub.append(el('span', null, isDir ? '文件夹' : size == null ? '文件' : fmtSize(size)));
    main.append(title, sub);
    row.append(main);

    const actions = el('div', 'row');
    actions.style.gap = '4px';
    if (isDir) {
      actions.append(button('进入', 'btn btn-outline btn-xs', () => enterDir(file)));
    } else {
      const download = button('下载', 'btn btn-outline btn-xs');
      download.addEventListener('click', () => downloadFile(file, download));
      actions.append(download);
    }
    actions.append(button('重命名', 'btn btn-ghost btn-xs', () => renameFile(file)));
    const remove = button('删除', 'btn btn-ghost btn-xs', () => deleteFile(file));
    remove.style.color = 'var(--error)';
    actions.append(remove);
    row.append(actions);
    return row;
  }

  /* ===================== 数据加载 ===================== */
  async function loadPlatforms() {
    state.platformsLoading = true;
    state.platformsError = '';
    renderPlatforms();
    try {
      const list = await invoke('cloud_platforms');
      if (!mounted()) return;
      state.platforms = (Array.isArray(list) ? list : []).map(normalizePlatform);
      // 当前浏览的网盘登录态可能已失效：退回网盘列表
      if (state.current) {
        const fresh = state.platforms.find((item) => item.id === state.current.id);
        if (!fresh || !fresh.logged_in) {
          const label = state.current.label;
          state.current = null;
          state.path = [];
          state.files = [];
          toast(`${label} 的登录状态已失效，请重新登录`, 'error');
        } else {
          if (!fresh.nickname) fresh.nickname = state.current.nickname;
          state.current = fresh;
        }
      }
    } catch (err) {
      if (!mounted()) return;
      state.platforms = [];
      state.platformsError = '读取网盘列表失败：' + errText(err);
    } finally {
      if (mounted()) {
        state.platformsLoading = false;
        renderPlatforms();
        renderBrowse();
      }
    }
  }

  async function loadDir(token) {
    if (!state.current) return;
    const platformId = state.current.id;
    state.filesLoading = true;
    state.filesError = '';
    state.files = [];
    renderList();
    try {
      const list = await invoke('cloud_list', { platform: platformId, dirToken: token });
      if (!mounted() || !state.current || state.current.id !== platformId) return;
      state.files = Array.isArray(list) ? list : [];
    } catch (err) {
      if (!mounted() || !state.current || state.current.id !== platformId) return;
      state.filesError = '读取目录失败：' + errText(err);
    } finally {
      if (mounted() && state.current && state.current.id === platformId) {
        state.filesLoading = false;
        renderList();
        renderCrumb();
      }
    }
  }

  async function refreshAll() {
    refreshBtn.disabled = true;
    try {
      await loadPlatforms();
      if (state.current) await loadDir(currentToken());
      if (mounted()) toast('已刷新', 'success');
    } finally {
      refreshBtn.disabled = false;
    }
  }

  /* ===================== 交互 ===================== */
  function pickPlatform(platform) {
    if (!platform.logged_in) {
      toast(`${platform.label} 尚未登录，请先到「设置 → 账号」完成登录`, 'error');
      return;
    }
    if (BROWSE_UNSUPPORTED.has(platform.id)) {
      toast(`${platform.label} 的个人盘浏览尚未接入，暂时只能登录保存账号`, 'info');
      return;
    }
    if (state.current && state.current.id === platform.id) return;
    state.current = platform;
    // 同步全局共享的网盘标识（app.js 的 state.platform，其他页面可参考）
    if (window.Yunx.state) window.Yunx.state.platform = platform.id;
    state.path = [];
    state.files = [];
    state.filesError = '';
    renderPlatforms();
    renderBrowse();
    loadDir(ROOT_TOKEN);
  }

  function closePlatform() {
    state.current = null;
    state.path = [];
    state.files = [];
    state.filesError = '';
    state.filesLoading = false;
    renderPlatforms();
    renderBrowse();
  }

  function currentToken() {
    return state.path.length ? state.path[state.path.length - 1].token : ROOT_TOKEN;
  }

  function enterDir(file) {
    const token = file.fid;
    if (!token) {
      toast('这个目录没有可用的 fid，无法进入', 'error');
      return;
    }
    state.path.push({ name: file.file_name || file.fname || '目录', token });
    renderCrumb();
    loadDir(token);
  }

  function goLevel(level) {
    if (level < 0 || level > state.path.length) return;
    state.path = state.path.slice(0, level);
    renderCrumb();
    loadDir(currentToken());
  }

  function goUp() {
    if (!state.path.length) return;
    goLevel(state.path.length - 1);
  }

  async function downloadFile(file, trigger) {
    const name = file.file_name || file.fname || '';
    const settings = currentSettings();
    const original = trigger.textContent;
    trigger.disabled = true;
    trigger.textContent = '加入中…';
    try {
      await invoke('cloud_download', {
        platform: state.current.id,
        fid: file.fid,
        fileName: name,
        saveDir: settings.saveDir,
        engine: settings.engine,
        threads: settings.threads,
      });
      toast(`「${name}」已加入下载队列`, 'success');
      trigger.textContent = '已加入';
      window.setTimeout(() => {
        if (trigger.isConnected) {
          trigger.disabled = false;
          trigger.textContent = original;
        }
      }, 1500);
    } catch (err) {
      trigger.disabled = false;
      trigger.textContent = original;
      toast(`下载「${name}」失败：${errText(err)}`, 'error');
    }
  }

  function deleteFile(file) {
    const name = file.file_name || file.fname || '';
    // body 用 DOM 节点：文件名里的 < > 等字符不会被当成 HTML
    const body = el('div');
    body.textContent = `确定要从网盘删除「${name}」吗？删除后不可恢复。`;
    window.Yunx.ui
      .dialog({
        title: '删除确认',
        body,
        confirmText: '删除',
        danger: true,
      })
      .then(async (confirmed) => {
        if (!confirmed || !state.current) return;
        try {
          await invoke('cloud_delete', { platform: state.current.id, fid: file.fid });
          toast(`已删除「${name}」`, 'success');
          if (mounted()) loadDir(currentToken());
        } catch (err) {
          toast('删除失败：' + errText(err), 'error');
        }
      });
  }

  async function renameFile(file) {
    const oldName = file.file_name || file.fname || '';
    let newName = null;
    try {
      newName = await window.Yunx.ui.prompt({
        title: '重命名',
        label: '新文件名',
        value: oldName,
        placeholder: '输入新的文件名',
        confirmText: '重命名',
      });
    } catch (_) {
      return;
    }
    const next = String(newName || '').trim();
    if (!next || next === oldName || !state.current) return;
    try {
      await invoke('cloud_rename', {
        platform: state.current.id,
        fid: file.fid,
        newName: next,
      });
      toast(`已重命名为「${next}」`, 'success');
      if (mounted()) loadDir(currentToken());
    } catch (err) {
      toast('重命名失败：' + errText(err), 'error');
    }
  }

  /* ===================== 启动 ===================== */
  renderPlatforms();
  renderBrowse();
  loadPlatforms();
}

window.Yunx.router.register('cloud', renderCloud);
