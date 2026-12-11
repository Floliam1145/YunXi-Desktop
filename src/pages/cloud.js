/*
 * 云盘页：网盘账号管理 + 个人盘浏览（对齐原版 CloudScreen：账号与云盘在同一页）。
 *
 * 依赖 app.js 的全局能力：Yunx.invoke / router / ui.toast/dialog / state.settings /
 * setSetting / fmtSize / openUrl；本文件不重复定义这些。
 *
 * 后端 command：
 *   cloud_platforms                    → [{ id, label, logged_in, nickname }]
 *   cloud_list(platform, dirToken)     → [{ fid, file_name, size, dir }]
 *   cloud_download(platform, fid, fileName, saveDir, engine, threads) → taskId
 *   cloud_delete(platform, fid) / cloud_rename(platform, fid, newName)
 *   accounts_list / account_active / account_set / account_remove / account_save
 *   login_start(platform) / login_poll(platform, sessionId) / login_cancel(sessionId)
 */
'use strict';

const CLOUD = (() => {
  const { invoke, router, ui, state } = window.Yunx;

  /* 平台兜底列表（cloud_platforms 不可用时） */
  const FALLBACK = [
    { id: 'quark', label: '夸克' },
    { id: 'uc', label: 'UC' },
    { id: 'baidu', label: '百度' },
    { id: 'c139', label: '天翼139' },
    { id: 'guangya', label: '光鸭' },
    { id: 'lanzou', label: '蓝奏' },
    { id: 'pan115', label: '115' },
    { id: 'pan123', label: '123' },
    { id: 'pan189', label: '天翼189' },
    { id: 'xunlei', label: '迅雷' },
  ];

  const view = {
    host: null,
    platforms: [],
    selected: null, // 当前浏览的平台 id
    stack: [], // 目录栈 [{ fid, name }]
    files: [],
    loading: false,
    dirLoading: false,
    error: '',
    // 账号面板展开状态
    accountsOpen: true,
  };

  // 网页登录会话（模块级：离开页面再回来可继续）
  let pendingLogin = null; // { platform, sessionId, statusText }
  let pollTimer = 0;

  /* ---------------- 小工具 ---------------- */
  function el(tag, cls, text) {
    const n = document.createElement(tag);
    if (cls) n.className = cls;
    if (text != null) n.textContent = text;
    return n;
  }
  function button(label, cls, onClick) {
    const b = el('button', cls, label);
    b.type = 'button';
    if (onClick) b.addEventListener('click', (e) => {
      e.preventDefault();
      onClick(e);
    });
    return b;
  }
  function errText(err) {
    const raw = err && err.message ? err.message : String(err || '');
    return raw.replace(/^Error:\s*/, '').trim() || '未知错误';
  }
  function toast(msg, type = 'info', ms) {
    if (ui && ui.toast) ui.toast(msg, type, ms || 2600);
  }
  function fmtSize(n) {
    const v = Number(n || 0);
    if (!v) return '';
    const u = ['B', 'KB', 'MB', 'GB', 'TB'];
    let i = 0;
    let x = v;
    while (x >= 1024 && i < u.length - 1) {
      x /= 1024;
      i += 1;
    }
    return x.toFixed(1) + ' ' + u[i];
  }
  function loadingBlock(text) {
    const d = el('div', 'loading-block');
    d.innerHTML = '<span class="spinner"></span>';
    d.append(el('span', null, text || '加载中…'));
    return d;
  }
  function emptyState(title, sub) {
    const d = el('div', 'empty-state');
    d.append(el('div', 'empty-title', title));
    if (sub) d.append(el('div', 'empty-sub', sub));
    return d;
  }
  function errorCard(message, onRetry) {
    const c = el('div', 'card stack');
    c.append(el('div', 'err', message));
    if (onRetry) c.append(button('重试', 'btn btn-sm btn-outline', onRetry));
    return c;
  }
  function rowBetween() {
    return el('div', 'row-between');
  }
  function settings() {
    return state.settings || {};
  }
  function activeAccountFor(platform) {
    const p = view.platforms.find((x) => x.id === platform);
    return p || null;
  }

  /* ---------------- 平台/账号加载 ---------------- */
  async function loadPlatforms() {
    view.loading = true;
    render();
    try {
      const list = await invoke('cloud_platforms');
      const arr = Array.isArray(list) ? list : [];
      view.platforms = arr.length ? arr : FALLBACK.map((f) => ({ ...f, logged_in: false, nickname: '' }));
    } catch (_) {
      view.platforms = FALLBACK.map((f) => ({ ...f, logged_in: false, nickname: '' }));
    } finally {
      view.loading = false;
      render();
    }
  }

  /* ---------------- 个人盘浏览 ---------------- */
  async function selectPlatform(id) {
    view.selected = id;
    view.stack = [];
    view.files = [];
    view.error = '';
    render();
    await loadDir('0');
  }

  async function loadDir(dirToken) {
    if (!view.selected) return;
    view.dirLoading = true;
    view.error = '';
    render();
    try {
      const files = await invoke('cloud_list', {
        platform: view.selected,
        dirToken: dirToken || '0',
      });
      view.files = Array.isArray(files) ? files : [];
    } catch (err) {
      view.error = errText(err);
    } finally {
      view.dirLoading = false;
      render();
    }
  }

  function enterDir(file) {
    view.stack.push({ fid: String(file.fid), name: String(file.file_name || '未命名') });
    loadDir(view.stack[view.stack.length - 1].fid);
  }
  function goUp() {
    if (!view.stack.length) return;
    view.stack.pop();
    const fid = view.stack.length ? view.stack[view.stack.length - 1].fid : '0';
    loadDir(fid);
  }
  function goRoot() {
    view.stack = [];
    loadDir('0');
  }
  function currentDirToken() {
    return view.stack.length ? view.stack[view.stack.length - 1].fid : '0';
  }

  async function downloadFile(file) {
    try {
      const name = String(file.file_name || '未命名');
      await invoke('cloud_download', {
        platform: view.selected,
        fid: String(file.fid),
        fileName: name,
        saveDir: String(settings().save_dir || ''),
        engine: String(settings().engine || 'builtin'),
        threads: Number(settings().threads || 8),
      });
      toast('已加入下载队列：' + name, 'success');
    } catch (err) {
      toast('下载失败：' + errText(err), 'error', 4000);
    }
  }

  async function deleteFile(file) {
    const name = String(file.file_name || '未命名');
    const ok = await ui.dialog({
      title: '删除文件',
      body: '确定删除「' + name + '」？此操作不可恢复。',
      confirmText: '删除',
    });
    if (!ok) return;
    try {
      await invoke('cloud_delete', { platform: view.selected, fid: String(file.fid) });
      toast('已删除：' + name, 'success');
      loadDir(currentDirToken());
    } catch (err) {
      toast('删除失败：' + errText(err), 'error', 4000);
    }
  }

  async function renameFile(file) {
    const name = String(file.file_name || '未命名');
    const next = await ui.prompt({ title: '重命名', label: '新文件名', value: name });
    if (!next || next === name) return;
    try {
      await invoke('cloud_rename', { platform: view.selected, fid: String(file.fid), newName: next });
      toast('已重命名', 'success');
      loadDir(currentDirToken());
    } catch (err) {
      toast('重命名失败：' + errText(err), 'error', 4000);
    }
  }

  /* ---------------- 账号：网页登录 ---------------- */
  function loginLabel(platform) {
    const p = view.platforms.find((x) => x.id === platform);
    return p ? p.label : platform;
  }

  async function startLogin(platformId) {
    if (pendingLogin) {
      toast('请先完成或取消当前登录', 'info');
      return;
    }
    try {
      const sessionId = await invoke('login_start', { platform: platformId });
      pendingLogin = { platform: platformId, sessionId, statusText: '等待在登录窗口完成登录…' };
      toast('已打开' + loginLabel(platformId) + '登录窗口', 'info');
      render();
      schedulePoll();
    } catch (err) {
      toast('打开登录窗口失败：' + errText(err), 'error', 4000);
    }
  }

  function schedulePoll() {
    if (pollTimer) clearTimeout(pollTimer);
    pollTimer = setTimeout(pollOnce, 1000);
  }

  async function pollOnce() {
    pollTimer = 0;
    const session = pendingLogin;
    if (!session || !view.host || !view.host.isConnected) return;
    try {
      const result = await invoke('login_poll', {
        platform: session.platform,
        sessionId: session.sessionId,
      });
      const status = result && result.status;
      if (status === 'waiting') {
        session.statusText = '等待在登录窗口完成登录…';
        render();
        schedulePoll();
        return;
      }
      if (status === 'logged_in') {
        pendingLogin = null;
        const cookie = String((result && result.cookie) || '').trim();
        if (cookie) {
          try {
            await invoke('account_save', {
              platform: session.platform,
              nickname: loginLabel(session.platform) + '账号',
              cookie,
              accessToken: '',
            });
          } catch (_) {
            /* 后端可能自行落库，忽略 */
          }
        }
        toast('登录成功，账号已保存', 'success');
        await loadPlatforms();
        return;
      }
      // failed / closed
      pendingLogin = null;
      toast(status === 'failed' ? '登录失败，请重试' : '登录窗口已关闭，登录已取消', 'error');
      await loadPlatforms();
    } catch (err) {
      if (!pendingLogin) return;
      toast('读取登录状态失败：' + errText(err), 'error');
      pendingLogin = null;
      try {
        await invoke('login_cancel', { sessionId: session.sessionId });
      } catch (_) {}
      render();
    }
  }

  async function cancelLogin() {
    const session = pendingLogin;
    if (!session) return;
    pendingLogin = null;
    if (pollTimer) {
      clearTimeout(pollTimer);
      pollTimer = 0;
    }
    try {
      await invoke('login_cancel', { sessionId: session.sessionId });
    } catch (_) {
      /* 用户可能已手动关窗 */
    }
    toast('已取消登录', 'info');
    render();
  }

  async function removeAccount(platformId) {
    const ok = await ui.dialog({
      title: '删除账号',
      body: '确定删除「' + loginLabel(platformId) + '」的账号？',
      confirmText: '删除',
    });
    if (!ok) return;
    try {
      await invoke('account_remove', { platform: platformId });
      toast('账号已删除', 'success');
      await loadPlatforms();
    } catch (err) {
      toast('删除失败：' + errText(err), 'error');
    }
  }

  /* ---------------- 渲染 ---------------- */
  function render() {
    const host = view.host;
    if (!host || !host.isConnected) return;
    host.replaceChildren();

    const head = el('div', 'page-head');
    const box = el('div', 'grow');
    box.append(el('h1', 'page-title', '云盘'));
    box.append(el('div', 'page-sub', '账号登录与个人盘浏览'));
    head.append(box);
    head.append(button('刷新', 'btn btn-sm btn-ghost', () => {
      loadPlatforms();
      if (view.selected) loadDir(currentDirToken());
    }));
    host.append(head);

    // 账号面板
    host.append(buildAccountsPanel());
    // 个人盘浏览
    host.append(buildBrowser());
  }

  function buildAccountsPanel() {
    const card = el('div', 'card stack');
    const headRow = el('div', 'row-between');
    headRow.append(el('div', 'section-title', '网盘账号'));
    const foldBtn = button(view.accountsOpen ? '收起' : '展开', 'btn btn-ghost btn-xs', () => {
      view.accountsOpen = !view.accountsOpen;
      render();
    });
    headRow.append(foldBtn);
    card.append(headRow);

    if (!view.accountsOpen) return card;

    if (view.loading) {
      card.append(loadingBlock('读取账号…'));
      return card;
    }

    view.platforms.forEach((platform) => {
      const row = el('div', 'list-row');
      const main = el('div', 'list-row-main');
      const titleRow = el('div', 'row');
      titleRow.append(el('div', 'list-row-title', platform.label || platform.id));
      if (platform.logged_in) {
        titleRow.append(el('span', 'badge badge-ok', '已登录'));
      }
      main.append(titleRow);
      const sub = el('div', 'list-row-sub');
      if (pendingLogin && pendingLogin.platform === platform.id) {
        sub.textContent = pendingLogin.statusText;
      } else if (platform.logged_in) {
        sub.textContent = platform.nickname || '账号已保存';
      } else {
        sub.textContent = '未登录';
      }
      main.append(sub);
      row.append(main);

      const actions = el('div', 'row');
      if (pendingLogin && pendingLogin.platform === platform.id) {
        actions.append(button('取消登录', 'btn btn-sm btn-outline', cancelLogin));
      } else {
        actions.append(button(platform.logged_in ? '重新登录' : '网页登录', 'btn btn-sm btn-outline', () => {
          startLogin(platform.id);
        }));
        if (platform.logged_in) {
          actions.append(button('删除', 'btn btn-sm btn-ghost', () => removeAccount(platform.id)));
        }
      }
      row.append(actions);
      card.append(row);
    });

    card.append(el('div', 'hint', '提示：登录窗口弹出后可在其中完成登录；若不想登录，点「取消登录」或直接关闭登录窗口。'));
    return card;
  }

  function buildBrowser() {
    const card = el('div', 'card stack');
    const title = el('div', 'row-between');
    title.append(el('div', 'section-title', '个人盘'));
    if (view.selected) {
      title.append(button('返回根目录', 'btn btn-ghost btn-xs', goRoot));
    }
    card.append(title);

    // 平台选择
    const chips = el('div', 'chips');
    view.platforms.forEach((platform) => {
      const chip = button(platform.label || platform.id, 'chip' + (view.selected === platform.id ? ' chip-primary' : ' chip-outline'), () => {
        if (!platform.logged_in) {
          toast('请先登录「' + (platform.label || platform.id) + '」', 'info');
          startLogin(platform.id);
          return;
        }
        if (view.selected !== platform.id) selectPlatform(platform.id);
      });
      if (!platform.logged_in) chip.classList.add('chip-dim');
      chips.append(chip);
    });
    card.append(chips);

    if (!view.selected) {
      card.append(emptyState('选择一个已登录的网盘', '账号登录后可浏览个人盘文件'));
      return card;
    }

    // 面包屑
    const crumbs = el('div', 'crumbs');
    crumbs.append(button('根目录', 'crumb' + (view.stack.length ? '' : ' current'), goRoot));
    view.stack.forEach((item, index) => {
      crumbs.append(el('span', 'crumb-sep', '/'));
      const isLast = index === view.stack.length - 1;
      crumbs.append(button(item.name, 'crumb' + (isLast ? ' current' : ''), () => {
        if (!isLast) {
          view.stack = view.stack.slice(0, index + 1);
          loadDir(currentDirToken());
        }
      }));
    });
    if (view.stack.length) {
      crumbs.append(button('↑ 上级', 'btn btn-ghost btn-xs', goUp));
    }
    card.append(crumbs);

    if (view.dirLoading) {
      card.append(loadingBlock('读取目录…'));
    } else if (view.error) {
      card.append(errorCard('读取失败：' + view.error, () => loadDir(currentDirToken())));
    } else if (!view.files.length) {
      card.append(emptyState('这个目录是空的', view.stack.length ? '点「↑ 上级」返回' : '换一个网盘试试'));
    } else {
      view.files.forEach((file) => card.append(buildFileRow(file)));
    }
    return card;
  }

  function buildFileRow(file) {
    const isDir = !!file.dir;
    const name = String(file.file_name || '未命名');
    const row = el('div', 'list-row');
    const main = el('div', 'list-row-main');
    main.append(el('div', 'list-row-title', name));
    main.append(el('div', 'list-row-sub', isDir ? '目录' : fmtSize(file.size) + ' · ' + (file.fid || '')));
    row.append(main);

    const actions = el('div', 'row');
    if (isDir) {
      actions.append(button('进入', 'btn btn-sm btn-outline', () => enterDir(file)));
    } else {
      actions.append(button('下载', 'btn btn-sm', () => downloadFile(file)));
    }
    actions.append(button('删除', 'btn btn-sm btn-ghost', () => deleteFile(file)));
    if (!isDir) actions.append(button('重命名', 'btn btn-sm btn-ghost', () => renameFile(file)));
    row.append(actions);
    return row;
  }

  /* ---------------- 页面入口 ---------------- */
  function renderCloud(host) {
    view.host = host;
    if (!view.platforms.length) {
      loadPlatforms();
    } else {
      render();
    }
    // 从别的页面回来时，如果还有未完成的登录，继续轮询
    if (pendingLogin && !pollTimer) schedulePoll();
  }

  router.register('cloud', renderCloud);
  return { renderCloud };
})();
