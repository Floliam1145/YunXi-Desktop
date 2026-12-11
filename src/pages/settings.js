/*
 * 设置页（原生 ES module，无框架无构建）
 *
 * 分区参考原版 Compose 的 SettingsScreen：
 *   账号      accounts_list / account_active；网页登录 login_start → login_poll（1s 轮询）
 *   下载引擎  engine_status / engine_prepare / engine_start / engine_stop
 *   外观      theme_color 色板 / 深色-浅色-跟随系统
 *   下载      threads / save_dir
 *   关于      跳转 about 页
 *
 * 只依赖 app.js 暴露的全局能力（本文件不重复定义）：
 *   window.Yunx.invoke / router / ui.toast / ui.dialog
 *   window.Yunx.state.settings   全局设置缓存
 *   window.Yunx.setSetting(key, value)  保存设置 + 应用主题 + 派发 yunx:settings
 */
'use strict';

/* ===================== 常量 ===================== */
/* 外观主题色（与设计稿一致的 4 个 Material 配色） */
const THEME_COLORS = [
  { hex: '#6750A4', name: '紫' },
  { hex: '#006A6A', name: '青' },
  { hex: '#7D5260', name: '玫瑰' },
  { hex: '#4A5C92', name: '蓝灰' },
];

/* cloud_platforms 读不到时的兜底平台列表（id 与后端约定一致） */
const FALLBACK_PLATFORMS = [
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

const ENGINE_LABELS = { aria2: 'Aria2', gopeed: 'Gopeed' };

/* 网页登录会话放在模块级：离开设置页再回来时，正在等待的登录可以继续轮询 */
let pendingLogin = null; // { platform, sessionId, statusText, errors }
/* 当前挂载的设置页控制表（供 yunx:settings 事件同步控件显示） */
let pageCtx = null;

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

/** 左侧标题 + 说明、右侧控件的一行 */
function rowBlock(title, subtitle) {
  const box = el('div', 'grow');
  box.append(el('div', 'field-label', title));
  if (subtitle) box.append(el('div', 'hint', subtitle));
  return box;
}

function normalizePlatform(raw) {
  const id = String((raw && raw.id) || '');
  const known = FALLBACK_PLATFORMS.find((item) => item.id === id);
  return {
    id,
    label: (raw && raw.label) || (known && known.label) || id || '未知网盘',
    logged_in: Boolean(raw && (raw.logged_in ?? raw.loggedIn)),
    nickname: (raw && (raw.nickname || raw.nickName)) || '',
  };
}

/** 分段选择器：返回 { el, set(value) } */
function segmented(options, initial, onChange) {
  const wrap = el('div', 'row');
  wrap.style.gap = '4px';
  wrap.style.flexWrap = 'wrap';
  let current = initial;
  const paint = () => {
    wrap.replaceChildren();
    options.forEach((option) => {
      const active = String(option.value) === String(current);
      const item = button(
        option.label,
        active ? 'btn btn-xs' : 'btn btn-outline btn-xs',
        () => {
          if (String(current) === String(option.value)) return;
          current = option.value;
          paint();
          onChange(option.value);
        },
      );
      item.dataset.value = String(option.value);
      item.setAttribute('aria-pressed', active ? 'true' : 'false');
      wrap.append(item);
    });
  };
  paint();
  return {
    el: wrap,
    set(value) {
      current = value;
      paint();
    },
  };
}

/** 主题色色板：返回 { el, set(hex) } */
function colorPicker(options, initial, onChange) {
  let current = normalizeHex(initial);
  const wrap = el('div', 'row');
  wrap.style.gap = '6px';
  wrap.style.flexWrap = 'wrap';
  const paint = () => {
    wrap.replaceChildren();
    options.forEach((option) => {
      const selected = normalizeHex(option.hex) === current;
      const item = button('', 'chip ' + (selected ? 'chip-primary' : 'chip-outline'));
      item.style.cursor = 'pointer';
      if (selected) item.style.border = '0';
      item.dataset.value = normalizeHex(option.hex);
      item.setAttribute('aria-pressed', selected ? 'true' : 'false');
      const dot = el('span');
      dot.style.cssText =
        `width:13px;height:13px;border-radius:50%;flex:none;background:${option.hex};` +
        'border:1px solid rgba(255,255,255,.25);';
      item.append(dot, document.createTextNode(option.name));
      item.title = option.hex;
      item.addEventListener('click', () => {
        if (normalizeHex(option.hex) === current) return;
        current = normalizeHex(option.hex);
        paint();
        onChange(option.hex);
      });
      wrap.append(item);
    });
  };
  paint();
  return {
    el: wrap,
    set(hex) {
      current = normalizeHex(hex);
      paint();
    },
  };
}

function normalizeHex(hex) {
  const value = String(hex || '').trim().toUpperCase();
  if (!value) return '';
  return value.startsWith('#') ? value : '#' + value;
}

/* ===================== 页面 ===================== */
function renderSettings(host) {
  host.replaceChildren();

  const Y = window.Yunx || {};
  const state = {
    settings: Object.assign({}, (Y.state && Y.state.settings) || {}),
    platforms: [],
    accounts: {}, // platform -> Account[]
    active: {}, // platform -> Account | null
    accountsLoading: true,
    accountsError: '',
    loginStarting: false,
    engineStatus: null,
    engineError: '',
    engineBusy: {}, // engine -> bool
  };
  const mounted = () => host.isConnected;
  /* 当前渲染出来的登录状态行，轮询时直接改文字 */
  let loginStatusEl = null;
  let pollTimer = null;

  /* ---------- 页头 ---------- */
  const refreshBtn = button('刷新', 'btn btn-outline btn-sm', () => refreshAll());
  host.append(pageHead('设置', '账号登录、下载引擎、外观与下载偏好；改动会立即保存。', refreshBtn));

  /* ===================== 账号 ===================== */
  host.append(el('div', 'section-title', '账号'));
  const accountCard = el('div', 'card stack');
  const accountList = el('div', 'stack');
  accountCard.append(accountList);
  host.append(accountCard);

  function renderAccounts() {
    accountList.replaceChildren();
    loginStatusEl = null;
    if (state.accountsLoading) {
      accountList.append(loadingBlock('正在读取账号…'));
      return;
    }
    if (state.accountsError) {
      const errRow = el('div', 'stack');
      errRow.append(el('div', 'err', state.accountsError));
      const errActions = el('div', 'row');
      errActions.append(button('重试', 'btn btn-outline btn-sm', () => loadAccounts()));
      errRow.append(errActions);
      accountList.append(errRow);
    }
    state.platforms.forEach((platform, index) => {
      accountList.append(accountBlock(platform));
      if (index < state.platforms.length - 1) accountList.append(el('div', 'divider'));
    });
  }

  function accountBlock(platform) {
    const block = el('div', 'stack');
    block.style.gap = '6px';
    block.dataset.platform = platform.id;

    const head = el('div', 'row-between');
    const name = el('div', null, platform.label);
    name.style.fontWeight = '600';
    const loggingHere = Boolean(pendingLogin && pendingLogin.platform === platform.id);
    const loginBtn = button(loggingHere ? '登录中…' : '网页登录', 'btn btn-outline btn-xs', () =>
      startLogin(platform),
    );
    loginBtn.title = '打开网盘官方登录页，登录完成后自动保存账号';
    loginBtn.disabled = Boolean(pendingLogin) || state.loginStarting;
    head.append(name, loginBtn);
    block.append(head);

    // 网页登录进行中：加载圈 + 状态文案 + 取消
    if (loggingHere) {
      const statusRow = el('div', 'row');
      const statusText = el('span', 'hint', pendingLogin.statusText || '等待在登录窗口完成登录…');
      statusText.style.color = 'var(--primary)';
      statusText.style.flex = '1';
      loginStatusEl = statusText;
      statusRow.append(
        el('span', 'spinner'),
        statusText,
        button('取消登录', 'btn btn-ghost btn-xs', () => cancelLogin()),
      );
      block.append(statusRow);
    }

    const accounts = state.accounts[platform.id] || [];
    const active = state.active[platform.id] || null;

    if (!accounts.length) {
      block.append(
        el(
          'div',
          'hint',
          platform.logged_in ? '已登录 · 正在读取账号信息…' : '未登录 · 登录后可浏览个人盘',
        ),
      );
      return block;
    }

    accounts.forEach((account) => {
      const isActive = Boolean(active && String(active.id) === String(account.id));
      const line = el('div', 'row');
      line.style.cssText = 'padding:5px 8px;border-radius:10px;' +
        (isActive ? 'background:var(--primary-soft);' : '');
      const nickname = el('div', 'grow truncate', account.nickname || account.id);
      nickname.title = account.nickname || account.id;
      line.append(nickname);
      if (isActive) {
        line.append(el('span', 'chip chip-primary', '当前'));
      } else {
        line.append(button('设为当前', 'btn btn-outline btn-xs', () => setActiveAccount(platform, account)));
      }
      const remove = button('删除', 'btn btn-ghost btn-xs', () => removeAccount(platform, account));
      remove.style.color = 'var(--error)';
      line.append(remove);
      block.append(line);
    });
    return block;
  }

  async function loadAccounts() {
    state.accountsLoading = true;
    state.accountsError = '';
    renderAccounts();
    try {
      const list = await invoke('cloud_platforms');
      state.platforms = (Array.isArray(list) ? list : []).map(normalizePlatform);
      if (!state.platforms.length) state.platforms = FALLBACK_PLATFORMS.map(normalizePlatform);
    } catch (err) {
      if (!mounted()) return;
      state.platforms = FALLBACK_PLATFORMS.map(normalizePlatform);
      state.accountsError = '读取网盘列表失败：' + errText(err);
    }

    // 10 个平台并行读取账号与活跃账号（本地命令，开销很小）
    const results = await Promise.all(
      state.platforms.map(async (platform) => {
        const [accounts, active] = await Promise.all([
          invoke('accounts_list', { platform: platform.id }).catch(() => []),
          invoke('account_active', { platform: platform.id }).catch(() => null),
        ]);
        return {
          id: platform.id,
          accounts: Array.isArray(accounts) ? accounts : [],
          active: active || null,
        };
      }),
    );
    if (!mounted()) return;
    results.forEach((item) => {
      state.accounts[item.id] = item.accounts;
      let active = item.active;
      if (!active && item.accounts.length) {
        // account_active 命令不可用时的兜底：用 cloud_platforms 返回的活跃账号昵称匹配
        const platform = state.platforms.find((p) => p.id === item.id);
        const nickname = platform && platform.nickname;
        if (nickname) active = item.accounts.find((a) => a.nickname === nickname) || null;
      }
      state.active[item.id] = active;
    });
    state.accountsLoading = false;
    renderAccounts();
  }

  async function setActiveAccount(platform, account) {
    try {
      await invoke('account_set', { platform: platform.id, accountId: account.id });
      toast(`已切换为「${account.nickname || account.id}」`, 'success');
      await loadAccounts();
    } catch (err) {
      toast('切换账号失败：' + errText(err), 'error');
    }
  }

  function removeAccount(platform, account) {
    const name = account.nickname || account.id;
    // body 用 DOM 节点：账号昵称里的 < > 等字符不会被当成 HTML
    const body = el('div');
    body.textContent = `确定删除「${name}」这个账号吗？删除后需要重新登录。`;
    window.Yunx.ui
      .dialog({
        title: '删除账号',
        body,
        confirmText: '删除',
        danger: true,
      })
      .then(async (confirmed) => {
        if (!confirmed) return;
        try {
          await invoke('account_remove', { platform: platform.id, accountId: account.id });
          toast('账号已删除', 'success');
          await loadAccounts();
        } catch (err) {
          toast('删除账号失败：' + errText(err), 'error');
        }
      });
  }

  /* ===================== 网页登录轮询 ===================== */
  function updateLoginStatusEl(session) {
    if (loginStatusEl) {
      loginStatusEl.textContent = session.statusText || '等待在登录窗口完成登录…';
    }
  }

  function schedulePoll() {
    if (pollTimer) clearTimeout(pollTimer);
    pollTimer = setTimeout(() => pollOnce(), 1000);
  }

  async function pollOnce() {
    pollTimer = null;
    const session = pendingLogin;
    if (!session || !host.isConnected) return; // 页面已切走：会话保留，下次进入设置页继续轮询
    try {
      // 后端 login_poll 需要 platform + sessionId 两个参数
      const result = await invoke('login_poll', {
        platform: session.platform,
        sessionId: session.sessionId,
      });
      if (pendingLogin !== session || !host.isConnected) return;
      const status = result && result.status;
      if (status === 'waiting') {
        session.errors = 0;
        session.statusText = '等待在登录窗口完成登录…';
        updateLoginStatusEl(session);
        schedulePoll();
        return;
      }
      if (status === 'logged_in') {
        pendingLogin = null;
        // 登录窗口抓到的 Cookie 由前端落库（后端 account_save；账号库每平台单账号，重复保存即覆盖）
        await saveLoggedInAccount(session, result && result.cookie);
        toast('登录成功，账号已保存', 'success');
        await loadAccounts();
        return;
      }
      // failed / closed
      pendingLogin = null;
      toast(status === 'failed' ? '登录失败，请重试' : '登录窗口已关闭，登录已取消', 'error');
      await loadAccounts();
    } catch (err) {
      if (pendingLogin !== session || !host.isConnected) return;
      session.errors = (session.errors || 0) + 1;
      if (session.errors >= 5) {
        pendingLogin = null;
        toast('读取登录状态失败：' + errText(err), 'error');
        await loadAccounts();
        return;
      }
      session.statusText = '读取登录状态失败，重试中…';
      updateLoginStatusEl(session);
      schedulePoll();
    }
  }

  /** 把网页登录拿到的 Cookie 存入账号库；account_save 不可用时静默跳过（视为后端已自行保存） */
  async function saveLoggedInAccount(session, cookie) {
    const value = String(cookie || '').trim();
    if (!value) return;
    const platform = state.platforms.find((p) => p.id === session.platform);
    const label = (platform && platform.label) || session.platform;
    try {
      await invoke('account_save', {
        platform: session.platform,
        nickname: label + '账号',
        cookie: value,
        accessToken: '',
      });
    } catch (err) {
      const message = errText(err);
      if (!/unknown command|not found|不存在|未注册|command .* not found/i.test(message)) {
        toast('登录成功，但保存账号失败：' + message, 'error');
      }
    }
  }

  async function startLogin(platform) {
    if (pendingLogin) {
      toast('请先完成或取消当前登录', 'info');
      return;
    }
    if (state.loginStarting) return;
    state.loginStarting = true;
    renderAccounts();
    try {
      const sessionId = await invoke('login_start', { platform: platform.id });
      if (!sessionId) throw new Error('login_start 未返回会话 id');
      pendingLogin = {
        platform: platform.id,
        sessionId,
        statusText: '等待在登录窗口完成登录…',
        errors: 0,
      };
      toast(`已打开${platform.label}登录窗口，请在其中完成登录`, 'info');
      schedulePoll();
    } catch (err) {
      toast(`打开${platform.label}登录窗口失败：` + errText(err), 'error');
    } finally {
      state.loginStarting = false;
      if (mounted()) renderAccounts();
      if (pendingLogin && pollTimer === null && host.isConnected) schedulePoll();
    }
  }

  async function cancelLogin() {
    const session = pendingLogin;
    if (!session) return;
    pendingLogin = null;
    if (pollTimer) {
      clearTimeout(pollTimer);
      pollTimer = null;
    }
    try {
      await invoke('login_cancel', { sessionId: session.sessionId });
    } catch (_) {
      /* 登录窗口可能已被用户手动关闭，忽略 */
    }
    toast('已取消登录', 'info');
    if (mounted()) renderAccounts();
  }

  /* ===================== 下载引擎 ===================== */
  host.append(el('div', 'section-title', '下载引擎'));
  const engineCard = el('div', 'card stack');
  const engineList = el('div', 'stack');
  engineCard.append(engineList);
  const enginePrefRow = el('div', 'row-between');
  const enginePrefCtrl = segmented(
    [
      { label: '内置', value: 'builtin' },
      { label: 'Aria2', value: 'aria2' },
      { label: 'Gopeed', value: 'gopeed' },
    ],
    state.settings.engine || 'builtin',
    async (value) => {
      if (await saveSetting('engine', value)) {
        toast(`默认引擎已切换为 ${value === 'builtin' ? '内置' : ENGINE_LABELS[value] || value}`, 'success');
      }
    },
  );
  enginePrefRow.append(
    rowBlock('默认下载引擎', '云盘页「下载」按钮创建任务时使用；内置引擎无需部署'),
    enginePrefCtrl.el,
  );
  engineCard.append(el('div', 'divider'), enginePrefRow);
  host.append(engineCard);

  function renderEngines() {
    engineList.replaceChildren();
    if (state.engineError) {
      const errRow = el('div', 'stack');
      errRow.append(el('div', 'err', state.engineError));
      const errActions = el('div', 'row');
      errActions.append(button('重试', 'btn btn-outline btn-sm', () => loadEngines()));
      errRow.append(errActions);
      engineList.append(errRow);
      return;
    }
    if (!state.engineStatus) {
      engineList.append(loadingBlock('正在读取下载引擎状态…'));
      return;
    }
    ['aria2', 'gopeed'].forEach((id, index) => {
      if (index > 0) engineList.append(el('div', 'divider'));
      engineList.append(engineBlock(id, state.engineStatus[id] || {}));
    });
  }

  function engineBlock(id, info) {
    const installed = Boolean(info && info.installed);
    const running = Boolean(info && info.running);
    const busy = Boolean(state.engineBusy[id]);

    const block = el('div', 'stack');
    block.style.gap = '8px';

    const head = el('div', 'row-between');
    const nameBox = el('div', 'row');
    const name = el('div', null, ENGINE_LABELS[id] || id);
    name.style.fontWeight = '600';
    const badgeText = !installed ? '未安装' : running ? '运行中' : '已停止';
    const badgeClass = !installed ? 'badge is-canceled' : running ? 'badge is-running' : 'badge is-paused';
    nameBox.append(name, el('span', badgeClass, badgeText));
    head.append(nameBox);
    block.append(head);

    const metaText = installed
      ? `版本 ${info.version ? 'v' + String(info.version).replace(/^v/i, '') : '未知'}`
      : '尚未部署，点「一键准备」自动下载并解压';
    block.append(el('div', 'hint', metaText));

    const actions = el('div', 'row');
    actions.style.flexWrap = 'wrap';
    actions.style.gap = '6px';
    if (!installed) {
      actions.append(engineBtn(id, 'engine_prepare', busy ? '准备中…' : '一键准备', 'btn btn-sm', busy));
    } else {
      actions.append(
        engineBtn(
          id,
          running ? 'engine_stop' : 'engine_start',
          busy ? '处理中…' : running ? '停止' : '启动',
          'btn btn-outline btn-sm',
          busy,
        ),
      );
      actions.append(engineBtn(id, 'engine_prepare', busy ? '处理中…' : '重新准备', 'btn btn-ghost btn-sm', busy));
    }
    block.append(actions);

    if (busy) {
      const busyRow = el('div', 'row');
      const busyText = el('span', 'hint', '正在执行，下载与解压可能需要几分钟，请稍候…');
      busyText.style.color = 'var(--primary)';
      busyRow.append(el('span', 'spinner'), busyText);
      block.append(busyRow);
    }
    return block;
  }

  function engineBtn(engineId, command, label, cls, disabled) {
    const item = button(label, cls, () => runEngineCommand(command, engineId));
    item.disabled = Boolean(disabled);
    return item;
  }

  async function loadEngines() {
    state.engineError = '';
    try {
      const status = await invoke('engine_status');
      if (!mounted()) return;
      state.engineStatus = status || {};
    } catch (err) {
      if (!mounted()) return;
      state.engineStatus = null;
      state.engineError = '读取下载引擎状态失败：' + errText(err);
    }
    renderEngines();
  }

  async function runEngineCommand(command, engineId) {
    if (state.engineBusy[engineId]) return;
    state.engineBusy[engineId] = true;
    renderEngines();
    try {
      await invoke(command, { engine: engineId });
      const done = { engine_start: '已启动', engine_stop: '已停止', engine_prepare: '准备完成' };
      toast(`${ENGINE_LABELS[engineId] || engineId} ${done[command] || '操作完成'}`, 'success');
    } catch (err) {
      toast(`${command === 'engine_prepare' ? '准备失败' : '操作失败'}：${errText(err)}`, 'error');
    } finally {
      state.engineBusy[engineId] = false;
      if (mounted()) await loadEngines();
    }
  }

  /* ===================== 外观 ===================== */
  host.append(el('div', 'section-title', '外观'));
  const appearanceCard = el('div', 'card stack');

  const themeColorRow = el('div', 'row-between');
  const themeColorCtrl = colorPicker(
    THEME_COLORS,
    state.settings.theme_color || '#6750A4',
    async (hex) => {
      if (await saveSetting('theme_color', hex)) toast('主题色已切换', 'success');
    },
  );
  themeColorRow.append(rowBlock('主题色', '应用主色，影响按钮、选中态与高亮'), themeColorCtrl.el);
  appearanceCard.append(themeColorRow, el('div', 'divider'));

  const themeModeRow = el('div', 'row-between');
  const themeModeCtrl = segmented(
    [
      { label: '跟随系统', value: 'auto' },
      { label: '深色', value: 'dark' },
      { label: '浅色', value: 'light' },
    ],
    state.settings.theme || 'dark',
    async (mode) => {
      if (await saveSetting('theme', mode)) {
        toast(mode === 'auto' ? '已切换为跟随系统' : mode === 'light' ? '已切换到浅色' : '已切换到深色', 'success');
      }
    },
  );
  themeModeRow.append(rowBlock('深浅色', '深色适合夜间，浅色适合白天，也可跟随系统'), themeModeCtrl.el);
  appearanceCard.append(themeModeRow);
  host.append(appearanceCard);

  /* ===================== 下载 ===================== */
  host.append(el('div', 'section-title', '下载'));
  const downloadCard = el('div', 'card stack');

  const threadsRow = el('div', 'row-between');
  const threadsCtrl = segmented(
    [4, 8, 16, 32].map((n) => ({ label: String(n), value: String(n) })),
    String(state.settings.threads || 8),
    async (value) => {
      if (await saveSetting('threads', Number(value))) toast(`线程数已设为 ${value}`, 'success');
    },
  );
  threadsRow.append(rowBlock('下载线程数', '分片下载使用的并发连接数，越大越快但更占带宽'), threadsCtrl.el);
  downloadCard.append(threadsRow, el('div', 'divider'));

  const saveDirField = el('div', 'field');
  saveDirField.append(el('div', 'field-label', '下载保存目录'));
  const saveDirRow = el('div', 'row');
  const saveDirInput = el('input', 'input grow');
  saveDirInput.type = 'text';
  saveDirInput.placeholder = '留空使用系统默认「下载」文件夹';
  saveDirInput.value = state.settings.save_dir || '';
  saveDirInput.spellcheck = false;
  const saveDirBtn = button('保存', 'btn btn-sm', async () => {
    if (await saveSetting('save_dir', saveDirInput.value.trim())) toast('保存目录已保存', 'success');
  });
  saveDirInput.addEventListener('keydown', (event) => {
    if (event.key === 'Enter') {
      event.preventDefault();
      saveDirBtn.click();
    }
  });
  saveDirRow.append(saveDirInput, saveDirBtn);
  saveDirField.append(saveDirRow, el('div', 'hint', '留空则使用系统默认下载文件夹。'));
  downloadCard.append(saveDirField);
  host.append(downloadCard);

  /* ===================== 关于入口 ===================== */
  host.append(el('div', 'section-title', '关于'));
  const aboutCard = el('div', 'card');
  const aboutRow = el('div', 'row-between');
  const aboutInfo = rowBlock('关于云析 RS', '版本信息、检查更新、开源协议与项目地址');
  const aboutBtn = button('查看', 'btn btn-outline btn-sm', () => {
    const router = window.Yunx && window.Yunx.router;
    if (router && typeof router.go === 'function') router.go('about');
    else toast('页面路由未就绪', 'error');
  });
  aboutRow.append(aboutInfo, aboutBtn);
  aboutCard.append(aboutRow);
  host.append(aboutCard);

  /* ===================== 设置读写 ===================== */
  async function saveSetting(key, value) {
    const Yunx = window.Yunx || {};
    try {
      if (typeof Yunx.setSetting === 'function') {
        // app.js 推荐路径：settings_set + 更新 state + applyTheme + 派发 yunx:settings
        await Yunx.setSetting(key, String(value));
      } else {
        await invoke('settings_set', { key, value: String(value) });
        if (!Yunx.state) Yunx.state = {};
        if (!Yunx.state.settings) Yunx.state.settings = {};
        Yunx.state.settings[key] = value;
        if (typeof Yunx.applyTheme === 'function') Yunx.applyTheme();
      }
    } catch (err) {
      toast(`保存设置失败：${errText(err)}`, 'error');
      return false;
    }
    state.settings[key] = value;
    return true;
  }

  /** 把当前设置同步到控件（首次渲染与别处修改设置时调用） */
  function applySettingsToControls() {
    const settings = (window.Yunx.state && window.Yunx.state.settings) || state.settings || {};
    state.settings = Object.assign({}, state.settings, settings);
    if (settings.theme_color) themeColorCtrl.set(settings.theme_color);
    if (settings.theme) themeModeCtrl.set(settings.theme);
    if (settings.engine) enginePrefCtrl.set(settings.engine);
    if (settings.threads) threadsCtrl.set(String(settings.threads));
    if (typeof settings.save_dir === 'string' && document.activeElement !== saveDirInput) {
      saveDirInput.value = settings.save_dir;
    }
  }

  async function refreshAll() {
    refreshBtn.disabled = true;
    try {
      applySettingsToControls();
      await Promise.all([loadAccounts(), loadEngines()]);
      if (mounted()) toast('已刷新', 'success');
    } finally {
      refreshBtn.disabled = false;
    }
  }

  /* ===================== 启动 ===================== */
  applySettingsToControls();
  renderAccounts();
  renderEngines();
  loadAccounts();
  loadEngines();
  // 从别的页面回来时，如果还有未完成的网页登录，继续轮询
  if (pendingLogin) schedulePoll();

  pageCtx = {
    sync: () => {
      if (host.isConnected) applySettingsToControls();
    },
  };
}

/* 别处（如解析页）修改设置时，同步设置页控件显示（模块级只挂一次） */
window.addEventListener('yunx:settings', () => {
  if (pageCtx && pageCtx.sync) pageCtx.sync();
});

window.Yunx.router.register('settings', renderSettings);
