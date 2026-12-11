/*
 * 账号页（对齐原版 CloudScreen 的两级结构，tab 名「账号」）：
 *   一级：网盘列表 —— 每张卡片显示登录状态与昵称；点卡片进入该网盘文件浏览
 *         （未登录则先打开登录窗口）；右上角「…」菜单：网页登录/重新登录、删除账号。
 *   二级：该网盘的文件浏览（← 返回网盘列表 / 面包屑 / 刷新 / 下载 / 删除 / 重命名）。
 *
 * 依赖 app.js 全局能力：Yunx.invoke / router / ui.toast/dialog/prompt / state.settings / fmtSize
 */
'use strict';

const ACCOUNTS = (() => {
  const { invoke, router, ui, state } = window.Yunx;

  /** 平台品牌色与徽标文字（网盘图标） */
  /** 平台品牌 logo（取自原版 resources/logos，200x200 PNG） */
  const LOGO_MAP = {
    quark: 'quark', uc: 'uc', baidu: 'baidu', c139: 'c139', guangya: 'guangya',
    lanzou: 'lanzou', pan115: 'pan115', pan123: '123pan', pan189: 'tianyi', xunlei: 'xunlei',
    douyin: 'douyin', xhs: 'xhs', bilibili: 'bilibili', pixiv: 'pixiv',
    kuaishou: 'kuaishou', weibo: 'weibo', acfun: 'acfun',
  };
  function platformLogo(platform, id) {
    const key = LOGO_MAP[id];
    if (!key) return null;
    const img = document.createElement('img');
    img.className = 'platform-logo-img';
    img.src = 'assets/logos/logo_' + key + '.png';
    img.alt = platform.label || id;
    img.loading = 'lazy';
    return img;
  }
  const PLATFORM_META = {
    quark: { color: '#4F7CFF', text: '夸' },
    uc: { color: '#FF8C00', text: 'UC' },
    baidu: { color: '#2E6BE6', text: '百' },
    c139: { color: '#E63946', text: '翼' },
    guangya: { color: '#00B4A0', text: '鸭' },
    lanzou: { color: '#6C5CE7', text: '蓝' },
    pan115: { color: '#3672F9', text: '115' },
    pan123: { color: '#FF6B35', text: '123' },
    pan189: { color: '#1C7FF2', text: '189' },
    xunlei: { color: '#00A9FF', text: '雷' },
  };

  /* 视频平台（对齐原版 VideoPlatform）：只存 Cookie，无文件浏览 */
  const VIDEO_PLATFORMS = [
    { id: 'douyin', label: '抖音', color: '#EE1B3C', text: '抖', needLogin: true, manual: false },
    { id: 'xhs', label: '小红书', color: '#FF2442', text: '红', needLogin: true, manual: false },
    { id: 'bilibili', label: '哔哩哔哩', color: '#00A1D6', text: 'B', needLogin: true, manual: false },
    { id: 'pixiv', label: 'Pixiv', color: '#0096FA', text: 'P', needLogin: true, manual: true },
    { id: 'kuaishou', label: '快手', color: '#FF7700', text: '快', needLogin: false, manual: false },
    { id: 'weibo', label: '微博', color: '#E6162D', text: '微', needLogin: false, manual: false },
    { id: 'acfun', label: 'AcFun', color: '#FD4C5C', text: 'A', needLogin: false, manual: false },
  ];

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
    mode: 'list', // list | browse
    platforms: [],
    selected: null,
    stack: [],
    files: [],
    search: '',
    navAnim: null, // 'in' | 'back'：进入/返回时播一次滑动动画
    loading: false,
    dirLoading: false,
    error: '',
    menuOpen: null, // 展开「…」菜单的平台 id
    videoMenuOpen: null, // 视频平台「…」菜单
    listAnim: true, // 平台列表下次渲染是否播入场动画（仅数据加载/刷新时）
    fileAnim: true, // 文件列表下次渲染是否播入场动画（仅目录切换/加载完成时）
    videoAccounts: undefined, // 视频平台登录态（undefined=未加载）
    menuX: 0,
    menuY: 0,
  };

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
      e.stopPropagation();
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
  function settings() {
    return state.settings || {};
  }
  function platformOf(id) {
    const found = view.platforms.find((p) => p.id === id);
    if (found) return found;
    const vp = VIDEO_PLATFORMS.find((p) => p.id === id);
    if (vp) return { id: vp.id, label: vp.label, logged_in: false, nickname: '' };
    return { id, label: id, logged_in: false, nickname: '' };
  }

  /* ---------------- 数据 ---------------- */
  async function loadVideoAccounts() {
    view.listAnim = true;
    try {
      const rows = await invoke('video_accounts');
      const map = {};
      (Array.isArray(rows) ? rows : []).forEach((r) => {
        map[String(r.platform).toLowerCase()] = r;
      });
      view.videoAccounts = map;
    } catch (_) {
      view.videoAccounts = {};
    }
    render();
  }

  async function loadPlatforms() {
    view.listAnim = true;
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

  async function loadDir(dirToken) {
    if (!view.selected) return;
    view.dirLoading = true;
    view.fileAnim = true;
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

  function currentDirToken() {
    return view.stack.length ? view.stack[view.stack.length - 1].fid : '0';
  }

  /* ---------------- 交互 ---------------- */
  async function openPlatform(platform) {
    view.menuOpen = null;
    if (!platform.logged_in) {
      // 未登录：网页登录平台弹内嵌登录，其余走账号密码登录
      if (supportsWebLogin(platform.id)) await startLogin(platform.id, true);
      else await startPasswordLogin(platform);
      return;
    }
    view.mode = 'browse';
    view.navAnim = 'in';
    view.selected = platform.id;
    view.stack = [];
    view.files = [];
    render(); // 立即滑入浏览视图（loading 状态）
    await loadDir('0');
  }

  function backToList() {
    view.search = '';
    view.mode = 'list';
    view.navAnim = 'back';
    view.listAnim = true;
    view.selected = null;
    view.stack = [];
    view.files = [];
    view.error = '';
    render();
  }

  function enterDir(file) {
    view.search = '';
    view.navAnim = 'in';
    view.stack.push({ fid: String(file.fid), name: String(file.file_name || '未命名') });
    loadDir(view.stack[view.stack.length - 1].fid);
  }
  function goUp() {
    view.search = '';
    if (!view.stack.length) return;
    view.navAnim = 'back';
    view.stack.pop();
    loadDir(currentDirToken());
  }
  function goRoot() {
    view.stack = [];
    loadDir('0');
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

  /** 支持网页登录的平台（其余如光鸭/蓝奏用账号密码登录） */
  const WEB_LOGIN_PLATFORMS = ['quark', 'uc', 'baidu', 'c139', 'pan123', 'pan115', 'pan189'];
  function supportsWebLogin(id) {
    return WEB_LOGIN_PLATFORMS.includes(String(id).toLowerCase());
  }

  /** 统一登录对话框：内部「密码登录 / 短信登录」页签（短信仅迅雷可用） */
  function loginDialog(platform) {
    return new Promise((resolve) => {
      const overlay = el('div', 'dialog-overlay');
      const box = el('div', 'dialog');
      box.append(el('div', 'dialog-title', (platform.label || platform.id) + ' 登录'));
      const allowSms = String(platform.id).toLowerCase() === 'xunlei';
      const body = el('div', 'dialog-body stack');

      // 页签
      const tabs = el('div', 'segmented');
      let mode = 'pwd';
      const pwdTab = button('密码登录', 'seg seg-active', () => switchMode('pwd'));
      const smsTab = button('短信登录', 'seg', () => switchMode('sms'));
      tabs.append(pwdTab);
      if (allowSms) tabs.append(smsTab);
      body.append(tabs);

      // ---- 密码面板 ----
      const pwdPanel = el('div', 'stack');
      const acc = el('input', 'input');
      acc.placeholder = '账号 / 手机号';
      const pwd = el('input', 'input');
      pwd.type = 'password';
      pwd.placeholder = '密码';
      pwdPanel.append(acc, pwd);

      // ---- 短信面板 ----
      const smsPanel = el('div', 'stack');
      smsPanel.hidden = true;
      const phone = el('input', 'input');
      phone.placeholder = '手机号';
      const sendRow = el('div', 'row');
      const sendBtn = button('发送验证码', 'btn btn-sm btn-outline', async () => {
        const mobile = phone.value.trim();
        if (!mobile) {
          showErr('请先输入手机号');
          return;
        }
        sendBtn.disabled = true;
        sendBtn.textContent = '发送中…';
        try {
          const r = await invoke('account_sms_send', { platform: platform.id, mobile });
          pendingSms = { creditKey: String(r.creditKey || ''), token: String(r.token || ''), mobile };
          sendBtn.textContent = '已发送';
          err.hidden = true;
          smsInput.focus();
        } catch (e) {
          sendBtn.disabled = false;
          sendBtn.textContent = '重新发送';
          showErr(errText(e));
        }
      });
      sendRow.append(sendBtn);
      const smsInput = el('input', 'input');
      smsInput.placeholder = '短信验证码';
      smsPanel.append(phone, sendRow, smsInput);

      const err = el('div', 'err');
      err.hidden = true;
      function showErr(msg) {
        err.hidden = false;
        err.textContent = msg;
      }
      body.append(pwdPanel, smsPanel, err);
      box.append(body);

      let pendingSms = null;
      function switchMode(next) {
        if (next === mode) return;
        const from = mode === 'pwd' ? pwdPanel : smsPanel;
        const to = next === 'pwd' ? pwdPanel : smsPanel;
        mode = next;
        pwdTab.classList.toggle('seg-active', next === 'pwd');
        if (allowSms) smsTab.classList.toggle('seg-active', next === 'sms');
        err.hidden = true;

        // 立即切换内容 + 新面板淡入（不做高度过渡，避免内容区被压出滚动条）
        from.hidden = true;
        to.hidden = false;
        to.classList.remove('panel-fade-in');
        void to.offsetWidth;
        to.classList.add('panel-fade-in');
        window.setTimeout(() => to.classList.remove('panel-fade-in'), 240);
        (next === 'pwd' ? acc : phone).focus();
      }

      const actions = el('div', 'dialog-actions');
      const closeDialog = (value) => {
        overlay.classList.add('dialog-leaving');
        window.setTimeout(() => {
          overlay.remove();
          resolve(value);
        }, 180);
      };
      const cancel = button('取消', 'btn btn-ghost', () => {
        closeDialog(false);
      });
      const ok = button('登录', 'btn', async () => {
        err.hidden = true;
        ok.disabled = true;
        ok.textContent = '登录中…';
        try {
          if (mode === 'pwd') {
            const account = acc.value.trim();
            const password = pwd.value;
            if (!account || !password) {
              showErr('请输入账号和密码');
              ok.disabled = false;
              ok.textContent = '登录';
              return;
            }
            const result = await invoke('account_password_login', {
              platform: platform.id,
              account,
              password,
            });
            if (result && result.status === 'need_sms') {
              // 迅雷触发安全验证：自动切到短信页签
              switchMode('sms');
              phone.value = String(result.mobile || account);
              pendingSms = {
                creditKey: String(result.creditKey || ''),
                token: String(result.token || ''),
                mobile: String(result.mobile || account),
              };
              sendBtn.textContent = '已发送';
              showErr('该账号需要短信验证：验证码已发送，请输入后登录');
              ok.disabled = false;
              ok.textContent = '验证并登录';
              return;
            }
            closeDialog(true);
            toast((platform.label || platform.id) + ' 登录成功', 'success');
            return;
          }
          // 短信模式
          if (!pendingSms) {
            showErr('请先点「发送验证码」');
            ok.disabled = false;
            ok.textContent = '验证并登录';
            return;
          }
          const code = smsInput.value.trim();
          if (!code) {
            showErr('请输入短信验证码');
            ok.disabled = false;
            ok.textContent = '验证并登录';
            return;
          }
          await invoke('account_sms_login', {
            platform: platform.id,
            mobile: pendingSms.mobile,
            smsCode: code,
            creditKey: pendingSms.creditKey,
            token: pendingSms.token,
          });
          closeDialog(true);
          toast((platform.label || platform.id) + ' 登录成功', 'success');
        } catch (e) {
          showErr(errText(e));
          ok.disabled = false;
          ok.textContent = mode === 'sms' ? '验证并登录' : '重试';
        }
      });
      actions.append(cancel, ok);
      box.append(actions);
      overlay.append(box);
      document.body.append(overlay);
      acc.focus();
      acc.addEventListener('keydown', (e) => { if (e.key === 'Enter') pwd.focus(); });
      pwd.addEventListener('keydown', (e) => { if (e.key === 'Enter') ok.click(); });
      phone.addEventListener('keydown', (e) => { if (e.key === 'Enter') sendBtn.click(); });
      smsInput.addEventListener('keydown', (e) => { if (e.key === 'Enter') ok.click(); });
    });
  }

  /** 手动填写 Cookie 对话框（网页登录异常时的保底方案） */
  function manualCookieDialog(platform) {
    return new Promise((resolve) => {
      const overlay = el('div', 'dialog-overlay');
      const box = el('div', 'dialog');
      box.append(el('div', 'dialog-title', (platform.label || platform.id) + ' 手动填写 Cookie'));
      const body = el('div', 'dialog-body stack');
      body.append(
        el('div', 'hint', '在系统浏览器登录该网盘后，从开发者工具复制整段 Cookie 粘贴到这里。')
      );
      const ta = el('textarea', 'textarea');
      ta.rows = 4;
      ta.placeholder = '粘贴 Cookie（形如 k1=v1; k2=v2; ...）';
      const nickname = el('input', 'input');
      nickname.placeholder = '备注名（可选）';
      const err = el('div', 'err');
      err.hidden = true;
      body.append(nickname, ta, err);
      box.append(body);
      const closeDialog = (value) => {
        overlay.classList.add('dialog-leaving');
        window.setTimeout(() => {
          overlay.remove();
          resolve(value);
        }, 180);
      };
      const actions = el('div', 'dialog-actions');
      actions.append(button('取消', 'btn btn-ghost', () => closeDialog(false)));
      const ok = button('保存', 'btn', async () => {
        const cookie = ta.value.trim();
        if (!cookie) {
          err.hidden = false;
          err.textContent = '请粘贴 Cookie';
          return;
        }
        ok.disabled = true;
        try {
          await invoke('account_save', {
            platform: platform.id,
            nickname: nickname.value.trim() || (platform.label || platform.id) + '（手动）',
            cookie,
            accessToken: '',
          });
          closeDialog(true);
          toast('Cookie 已保存', 'success');
        } catch (e) {
          err.hidden = false;
          err.textContent = errText(e);
          ok.disabled = false;
        }
      });
      actions.append(ok);
      box.append(actions);
      overlay.append(box);
      document.body.append(overlay);
      ta.focus();
    });
  }

  async function startManualCookie(platform) {
    view.menuOpen = null;
    render();
    const ok = await manualCookieDialog(platform);
    if (ok) await loadPlatforms();
  }

  async function startPasswordLogin(platform) {
    view.menuOpen = null;
    render();
    const ok = await loginDialog(platform);
    if (ok) await loadPlatforms();
  }

  async function startSmsLogin(platform) {
    await startPasswordLogin(platform);
  }

  /** 手动填写 Cookie 对话框（网页登录异常时的保底方案） */
  function manualCookieDialog(platform) {
    return new Promise((resolve) => {
      const overlay = el('div', 'dialog-overlay');
      const box = el('div', 'dialog');
      box.append(el('div', 'dialog-title', (platform.label || platform.id) + ' 手动填写 Cookie'));
      const body = el('div', 'dialog-body stack');
      body.append(
        el('div', 'hint', '在系统浏览器登录该网盘后，从开发者工具复制整段 Cookie 粘贴到这里。')
      );
      const ta = el('textarea', 'textarea');
      ta.rows = 4;
      ta.placeholder = '粘贴 Cookie（形如 k1=v1; k2=v2; ...）';
      const nickname = el('input', 'input');
      nickname.placeholder = '备注名（可选）';
      const err = el('div', 'err');
      err.hidden = true;
      body.append(nickname, ta, err);
      box.append(body);
      const closeDialog = (value) => {
        overlay.classList.add('dialog-leaving');
        window.setTimeout(() => {
          overlay.remove();
          resolve(value);
        }, 180);
      };
      const actions = el('div', 'dialog-actions');
      actions.append(button('取消', 'btn btn-ghost', () => closeDialog(false)));
      const ok = button('保存', 'btn', async () => {
        const cookie = ta.value.trim();
        if (!cookie) {
          err.hidden = false;
          err.textContent = '请粘贴 Cookie';
          return;
        }
        ok.disabled = true;
        try {
          await invoke('account_save', {
            platform: platform.id,
            nickname: nickname.value.trim() || (platform.label || platform.id) + '（手动）',
            cookie,
            accessToken: '',
          });
          closeDialog(true);
          toast('Cookie 已保存', 'success');
        } catch (e) {
          err.hidden = false;
          err.textContent = errText(e);
          ok.disabled = false;
        }
      });
      actions.append(ok);
      box.append(actions);
      overlay.append(box);
      document.body.append(overlay);
      ta.focus();
    });
  }

  async function startManualCookie(platform) {
    view.menuOpen = null;
    render();
    const ok = await manualCookieDialog(platform);
    if (ok) await loadPlatforms();
  }

  async function startPasswordLogin(platform) {
    view.menuOpen = null;
    render();
    const ok = await loginDialog(platform);
    if (ok === 'need_sms') {
      await startSmsLogin(platform);
      return;
    }
    if (ok) await loadPlatforms();
  }

  async function startSmsLogin(platform) {
    view.menuOpen = null;
    render();
    const ok = await startSmsLogin(platform);
    if (ok) await loadPlatforms();
  }

  /* ---------------- 网页登录 ---------------- */
  function loginLabel(platformId) {
    return platformOf(platformId).label || platformId;
  }

  async function startLogin(platformId, enterBrowse) {
    if (pendingLogin) {
      toast('请先完成或取消当前登录', 'info');
      return;
    }
    try {
      const sessionId = await invoke('login_start', { platform: platformId });
      pendingLogin = {
        platform: platformId,
        sessionId,
        statusText: '等待在登录窗口完成登录…',
        enterBrowse: !!enterBrowse, // 只有「点卡片」发起的登录才在成功后进入浏览
      };
      toast('已打开' + loginLabel(platformId) + '登录窗口，登录完成后自动保存', 'info');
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
          } catch (_) {}
        }
        toast('登录成功，账号已保存', 'success');
        if (VIDEO_PLATFORMS.some((p) => p.id === session.platform)) {
          await loadVideoAccounts();
        } else {
          await loadPlatforms();
        }
        if (session.enterBrowse) {
          // 点卡片发起：登录成功后进入该网盘浏览
          const p = platformOf(session.platform);
          if (p) openPlatform({ ...p, logged_in: true });
        }
        return;
      }
      pendingLogin = null;
      toast(status === 'failed' ? '登录失败，请重试' : '登录窗口已关闭，登录已取消', 'error');
      await loadPlatforms();
    } catch (err) {
      if (!pendingLogin) return;
      pendingLogin = null;
      try {
        await invoke('login_cancel', { sessionId: session.sessionId });
      } catch (_) {}
      toast('读取登录状态失败：' + errText(err), 'error');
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
    } catch (_) {}
    toast('已取消登录', 'info');
    render();
  }

  /** 多账号管理：列出该平台所有账号，可切换活跃账号 / 删除单个账号 */
  async function openAccountsDialog(platform) {
    view.menuOpen = null;
    render();
    let accounts = [];
    try {
      accounts = await invoke('accounts_list', { platform: platform.id });
    } catch (_) {
      accounts = [];
    }
    let activeId = '';
    try {
      const act = await invoke('account_active', { platform: platform.id });
      activeId = (act && act.id) || '';
    } catch (_) {}
    return new Promise((resolve) => {
      const overlay = el('div', 'dialog-overlay');
      const box = el('div', 'dialog');
      box.append(el('div', 'dialog-title', (platform.label || platform.id) + ' 账号管理'));
      const body = el('div', 'dialog-body stack');
      if (!accounts.length) {
        body.append(el('div', 'empty-title', '还没有保存的账号'));
      }
      accounts.forEach((acc) => {
        const row = el('div', 'list-row');
        const main = el('div', 'list-row-main');
        const titleRow = el('div', 'row');
        titleRow.append(el('div', 'list-row-title', acc.nickname || acc.id || '账号'));
        if (acc.id === activeId) titleRow.append(el('span', 'badge badge-ok', '当前'));
        main.append(titleRow);
        main.append(el('div', 'list-row-sub', '更新于 ' + new Date(Number(acc.updated_at) || Date.now()).toLocaleString()));
        row.append(main);
        const actions = el('div', 'row');
        if (acc.id !== activeId) {
          actions.append(button('设为当前', 'btn btn-sm btn-outline', async () => {
            try {
              await invoke('account_set', { platform: platform.id, accountId: acc.id });
              toast('已切换账号', 'success');
              closeDialog(true);
            } catch (e) {
              toast('切换失败：' + errText(e), 'error');
            }
          }));
        }
        actions.append(button('删除', 'btn btn-sm btn-ghost', async () => {
          try {
            await invoke('account_remove', { platform: platform.id, accountId: acc.id });
            toast('账号已删除', 'success');
            closeDialog(true);
            openAccountsDialog(platform);
          } catch (e) {
            toast('删除失败：' + errText(e), 'error');
          }
        }));
        row.append(actions);
        body.append(row);
      });
      box.append(body);
      const actions = el('div', 'dialog-actions');
      const closeDialog = (value) => {
        overlay.classList.add('dialog-leaving');
        window.setTimeout(() => {
          overlay.remove();
          resolve(value);
        }, 180);
      };
      const addBtn = button('添加账号', 'btn btn-outline', () => {
        closeDialog(false);
        const webLogin = supportsWebLogin(platform.id);
        if (webLogin) startLogin(platform.id, true);
        else startPasswordLogin(platform);
      });
      actions.append(button('关闭', 'btn btn-ghost', () => closeDialog(false)), addBtn);
      box.append(actions);
      overlay.append(box);
      document.body.append(overlay);
    });
  }

  async function startAccountManager(platform) {
    const changed = await openAccountsDialog(platform);
    if (changed) await loadPlatforms();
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
    host.classList.remove('page-enter');
    // 立即播滑动动画（点击即进入，不必等目录加载完成）。
    // 注意：后续「加载完成」的 render 不要移除动画类，否则会打断正在播的滑动。
    if (view.navAnim === 'in') {
      host.classList.remove('browse-in', 'browse-back');
      void host.offsetWidth; // 强制重排以重启动画
      host.classList.add('browse-in');
      view.navAnim = null;
    } else if (view.navAnim === 'back') {
      host.classList.remove('browse-in', 'browse-back');
      void host.offsetWidth;
      host.classList.add('browse-back');
      view.navAnim = null;
    }
    if (view.mode === 'browse') renderBrowse(host);
    else renderList(host);
    // 菜单打开时：点页面其它位置关闭
    if (view.menuOpen || view.videoMenuOpen) {
      setTimeout(() => {
        const close = (e) => {
          if (!e.target.closest || (!e.target.closest('.dropdown-menu') && !e.target.closest('button.icon-btn'))) {
            view.menuOpen = null;
            view.videoMenuOpen = null;
            render();
          }
          document.removeEventListener('click', close);
        };
        document.addEventListener('click', close);
      }, 0);
    }
  }

  function renderList(host) {
    const head = el('div', 'page-head');
    const box = el('div', 'grow');
    box.append(el('h1', 'page-title', '账号'));
    box.append(el('div', 'page-sub', '网盘登录与个人盘浏览'));
    head.append(box);
    head.append(button('刷新', 'btn btn-sm btn-ghost', loadPlatforms));
    host.append(head);

    if (view.loading) {
      host.append(loadingBlock('读取账号…'));
      return;
    }

    const list = el('div', 'list');
    if (view.listAnim) list.classList.add('list-enter');
    view.platforms.forEach((platform) => {
      const card = el('div', 'list-row clickable');
      const logo = platformLogo(platform, platform.id);
      if (logo) {
        card.append(logo);
      } else {
        const meta = PLATFORM_META[platform.id] || { color: '#6750A4', text: '盘' };
        const iconBox = el('div', 'platform-logo');
        iconBox.style.background = meta.color + '22';
        iconBox.style.color = meta.color;
        iconBox.textContent = meta.text;
        card.append(iconBox);
      }

      const main = el('div', 'list-row-main');
      const titleRow = el('div', 'row');
      titleRow.append(el('div', 'list-row-title', platform.label || platform.id));
      if (platform.logged_in) titleRow.append(el('span', 'badge badge-ok', '已登录'));
      main.append(titleRow);
      const sub = el('div', 'list-row-sub');
      if (pendingLogin && pendingLogin.platform === platform.id) sub.textContent = pendingLogin.statusText;
      else if (platform.logged_in) sub.textContent = platform.nickname || '点击进入个人盘';
      else sub.textContent = '点击登录后浏览个人盘';
      main.append(sub);
      card.append(main);

      // 右上角「…」菜单
      const actions = el('div', 'row relative');
      const menuBtn = button('⋯', 'icon-btn', (e) => {
        e.stopPropagation();
        view.menuOpen = view.menuOpen === platform.id ? null : platform.id;
        view.menuX = e.clientX;
        view.menuY = e.clientY;
        // 立刻用点击坐标定位菜单（此时菜单元素尚未布局）
        const rect = e.currentTarget.getBoundingClientRect();
        view.menuX = rect.right;
        view.menuY = rect.bottom;
        render();
      });
      menuBtn.title = '更多';
      actions.append(menuBtn);
      if (view.menuOpen === platform.id) {
        const menu = el('div', 'dropdown-menu');
        menu.addEventListener('click', (event) => event.stopPropagation());
        if (pendingLogin && pendingLogin.platform === platform.id) {
          menu.append(button('取消登录', 'dropdown-item', () => cancelLogin()));
        } else {
          const webLogin = supportsWebLogin(platform.id);
          if (webLogin) {
            menu.append(button(platform.logged_in ? '重新登录' : '网页登录', 'dropdown-item', () => {
              view.menuOpen = null;
              startLogin(platform.id, false);
            }));
          } else {
            menu.append(button(platform.logged_in ? '重新登录' : '账号登录', 'dropdown-item', () => {
              view.menuOpen = null;
              startPasswordLogin(platform);
            }));
          }
          menu.append(button('手动填 Cookie', 'dropdown-item', () => {
            view.menuOpen = null;
            startManualCookie(platform);
          }));
          if (platform.logged_in) {
            menu.append(button('账号管理', 'dropdown-item', () => {
              view.menuOpen = null;
              startAccountManager(platform);
            }));
          }

        }
        // fixed 定位到按钮下方（用点击时记录的按钮坐标）；下方空间不足则向上展开
        const menuH = menu.children.length * 38 + 12;
        const spaceBelow = window.innerHeight - view.menuY;
        const openUp = spaceBelow < menuH + 10;
        menu.style.right = Math.max(8, window.innerWidth - view.menuX) + 'px';
        if (openUp) {
          menu.style.bottom = Math.max(8, window.innerHeight - view.menuY + 6) + 'px';
          menu.style.top = 'auto';
        } else {
          menu.style.top = (view.menuY + 6) + 'px';
          menu.style.bottom = 'auto';
        }
        actions.append(menu);
      }
      card.append(actions);

      card.addEventListener('click', () => openPlatform(platform));
      list.append(card);
    });
    host.append(list);

    const tip = el('div', 'hint');
    tip.textContent = '点网盘卡片可登录并浏览个人盘；登录后可在「⋯」里管理多个账号。';
    host.append(tip);

    // —— 视频平台分区 ——
    host.append(el('div', 'section-title', '视频平台'));
    const vlist = el('div', 'list');
    if (view.listAnim) vlist.classList.add('list-enter');
    view.listAnim = false; // 入场动画只播一次（菜单开合/搜索等重渲染不再播）
    VIDEO_PLATFORMS.forEach((vp) => {
      const acc = (view.videoAccounts || {})[vp.id];
      const card = el('div', 'list-row clickable');
      const logo = platformLogo({ label: vp.label }, vp.id);
      if (logo) {
        card.append(logo);
      } else {
        const iconBox = el('div', 'platform-logo');
        iconBox.style.background = vp.color + '22';
        iconBox.style.color = vp.color;
        iconBox.textContent = vp.text;
        card.append(iconBox);
      }
      const main = el('div', 'list-row-main');
      const titleRow = el('div', 'row');
      titleRow.append(el('div', 'list-row-title', vp.label));
      if (acc) titleRow.append(el('span', 'badge badge-ok', '已登录'));
      else if (!vp.needLogin) titleRow.append(el('span', 'badge', '无需登录'));
      main.append(titleRow);
      main.append(
        el(
          'div',
          'list-row-sub',
          acc
            ? (acc.nickname || '已保存登录态')
            : vp.needLogin
              ? (vp.manual ? '点击手动填写 Cookie' : '点击网页登录后可解析高清/受限内容')
              : '匿名即可解析，无需登录'
        )
      );
      card.append(main);
      card.addEventListener('click', () => {
        if (!vp.needLogin) {
          toast(vp.label + ' 无需登录，匿名即可解析', 'info');
          return;
        }
        if (acc) {
          toast(vp.label + ' 已登录' + (acc.nickname ? '（' + acc.nickname + '）' : ''), 'info');
          return;
        }
        if (vp.manual) startManualCookie({ id: vp.id, label: vp.label });
        else startLogin(vp.id, false);
      });
      // 「⋯」菜单：登录 / 退出登录
      const actions = el('div', 'row relative');
      const menuBtn = button('⋯', 'icon-btn', (e) => {
        e.stopPropagation();
        view.videoMenuOpen = view.videoMenuOpen === vp.id ? null : vp.id;
        const rect = e.currentTarget.getBoundingClientRect();
        view.menuX = rect.right;
        view.menuY = rect.bottom;
        render();
      });
      actions.append(menuBtn);
      if (view.videoMenuOpen === vp.id) {
        const menu = el('div', 'dropdown-menu');
        menu.addEventListener('click', (event) => event.stopPropagation());
        if (vp.needLogin) {
          if (acc) {
            menu.append(button('重新登录', 'dropdown-item', () => {
              view.videoMenuOpen = null;
              if (vp.manual) startManualCookie({ id: vp.id, label: vp.label });
              else startLogin(vp.id, false);
            }));
            menu.append(button('退出登录', 'dropdown-item danger', async () => {
              view.videoMenuOpen = null;
              try {
                await invoke('account_remove', { platform: vp.id, accountId: null });
                toast('已退出 ' + vp.label, 'info');
                loadVideoAccounts();
              } catch (e) {
                toast('退出失败：' + errText(e), 'error');
              }
            }));
          } else {
            menu.append(button(vp.manual ? '手动填 Cookie' : '网页登录', 'dropdown-item', () => {
              view.videoMenuOpen = null;
              if (vp.manual) startManualCookie({ id: vp.id, label: vp.label });
              else startLogin(vp.id, false);
            }));
          }
        } else {
          menu.append(button('无需登录', 'dropdown-item', () => {
            view.videoMenuOpen = null;
            render();
          }));
        }
        const menuH = menu.children.length * 38 + 12;
        const spaceBelow = window.innerHeight - view.menuY;
        menu.style.right = Math.max(8, window.innerWidth - view.menuX) + 'px';
        if (spaceBelow < menuH + 10) {
          menu.style.bottom = Math.max(8, window.innerHeight - view.menuY + 6) + 'px';
          menu.style.top = 'auto';
        } else {
          menu.style.top = view.menuY + 6 + 'px';
          menu.style.bottom = 'auto';
        }
        actions.append(menu);
      }
      card.append(actions);
      vlist.append(card);
    });
    host.append(vlist);
    if (view.videoAccounts === undefined) loadVideoAccounts();
  }

  function renderBrowse(host) {
    const platform = platformOf(view.selected);
    const head = el('div', 'browse-head');
    const back = button('', 'icon-btn', () => {
      if (view.stack.length) goUp();
      else backToList();
    });
    back.innerHTML = '<svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="15 18 9 12 15 6"></polyline></svg>';
    back.title = view.stack.length ? '返回上一级' : '返回网盘列表';
    const box = el('div', 'grow');
    const dirName = view.stack.length ? view.stack[view.stack.length - 1].name : (platform.label || platform.id) + ' · 个人盘';
    box.append(el('div', 'browse-title', dirName));
    box.append(el('div', 'browse-sub', (platform.label || platform.id) + (view.files.length ? ' · ' + view.files.length + ' 项' : '')));
    head.append(back, box);
    head.append(el('span', 'badge badge-ok', '已登录'));
    host.append(head);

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
    if (view.stack.length) crumbs.append(button('↑ 上级', 'btn btn-ghost btn-xs', goUp));
    host.append(crumbs);

    // 搜索框（过滤当前目录的文件名）
    const searchWrap = el('div', 'search-row');
    const searchIcon = el('span', 'search-icon');
    searchIcon.innerHTML = '<svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="11" cy="11" r="7"></circle><line x1="21" y1="21" x2="16.65" y2="16.65"></line></svg>';
    const searchInput = el('input', 'input');
    searchInput.placeholder = '搜索当前目录';
    searchInput.value = view.search || '';
    searchInput.addEventListener('input', () => {
      view.search = searchInput.value;
      render();
    });
    searchWrap.append(searchIcon, searchInput);
    host.append(searchWrap);

    if (pendingLogin && pendingLogin.enterBrowse && pendingLogin.platform === view.selected) {
      const waitCard = el('div', 'card stack');
      waitCard.append(loadingBlock('等待登录完成…'));
      waitCard.append(el('div', 'hint', '登录成功后会自动加载该网盘的文件列表'));
      waitCard.append(button('取消登录', 'btn btn-sm btn-outline', cancelLogin));
      host.append(waitCard);
      return;
    }
    if (view.dirLoading) {
      host.append(loadingBlock('读取目录…'));
    } else if (view.error) {
      host.append(errorCard('读取失败：' + view.error, () => loadDir(currentDirToken())));
    } else if (!view.files.length) {
      host.append(emptyState('这个目录是空的', view.stack.length ? '点「↑ 上级」返回' : '换一个网盘试试'));
    } else {
      const keyword = String(view.search || '').trim().toLowerCase();
      const files = keyword
        ? view.files.filter((file) => String(file.file_name || '').toLowerCase().includes(keyword))
        : view.files;
      if (keyword && !files.length) {
        host.append(emptyState('没有匹配的文件', '试试换个关键词，或清空搜索'));
      } else {
        const list = el('div', 'list');
        if (view.fileAnim) list.classList.add('list-enter');
        files.forEach((file) => list.append(buildFileRow(file)));
        host.append(list);
      }
    }
  }

  function buildFileRow(file) {
    const isDir = !!file.dir;
    const name = String(file.file_name || '未命名');
    const row = el('div', 'list-row' + (isDir ? ' clickable' : ''));
    const iconBox = el('div', 'file-icon');
    iconBox.innerHTML = '<svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="' + (isDir ? 'M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2z' : 'M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z') + '"></path></svg>';
    row.append(iconBox);

    const main = el('div', 'list-row-main');
    main.append(el('div', 'list-row-title', name));
    main.append(el('div', 'list-row-sub', isDir ? '目录' : fmtSize(file.size)));
    row.append(main);

    const actions = el('div', 'row');
    if (!isDir) {
      actions.append(button('下载', 'btn btn-sm', () => downloadFile(file)));
      actions.append(button('重命名', 'btn btn-sm btn-ghost', () => renameFile(file)));
    }
    actions.append(button('删除', 'btn btn-sm btn-ghost', () => deleteFile(file)));
    // 行内按钮点击不触发整行（进入目录/下载）
    actions.addEventListener('click', (event) => event.stopPropagation());
    row.append(actions);
    // 整行点击：目录直接进入，文件直接下载
    row.addEventListener('click', () => {
      if (isDir) enterDir(file);
      else downloadFile(file);
    });
    return row;
  }

  /* ---------------- 页面入口 ---------------- */
  function renderAccounts(host) {
    view.host = host;
    if (view.mode === 'browse') {
      render();
      if (pendingLogin && !pollTimer) schedulePoll();
      return;
    }
    if (!view.platforms.length) loadPlatforms();
    else render();
    if (pendingLogin && !pollTimer) schedulePoll();
  }

  router.register('cloud', renderAccounts);
  return { renderAccounts };
})();
