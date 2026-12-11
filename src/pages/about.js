/*
 * 关于页（原生 ES module，无框架无构建）
 *
 * 参考原版 Compose 的 AboutScreen：版本信息 + 检查更新 + 开源与许可 + 数据隐私 + 免责声明。
 * 与后端契约见 docs/api-contract.md：ping / check_update / open_url。
 *
 * 只依赖 app.js 暴露的全局能力（本文件不重复定义）：
 *   window.Yunx.invoke / router / ui.toast / openUrl
 */
'use strict';

/* 链接地址（与后端 update.rs 使用的仓库保持一致） */
const REPO_URL = 'https://github.com/Floliam1145/YunXi-Desktop';
const UPSTREAM_URL = 'https://github.com/CYQawa/YunX';
const LICENSE_URL = 'https://www.gnu.org/licenses/agpl-3.0.txt';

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

function hint(text) {
  return el('div', 'hint', text);
}

function actionRow(...buttons) {
  const row = el('div', 'row');
  row.style.flexWrap = 'wrap';
  row.style.gap = '6px';
  buttons.forEach((item) => {
    if (item) row.append(item);
  });
  return row;
}

/** 用系统浏览器打开链接（app.js 的 openUrl：失败会退回复制链接） */
async function openUrl(url) {
  if (!url) {
    toast('没有可打开的链接', 'error');
    return;
  }
  const Yunx = window.Yunx || {};
  if (typeof Yunx.openUrl === 'function') {
    await Yunx.openUrl(url);
    return;
  }
  try {
    await invoke('open_url', { url });
  } catch (err) {
    toast('打开链接失败：' + errText(err), 'error');
  }
}

/* ===================== 页面 ===================== */
function renderAbout(host) {
  host.replaceChildren();

  const state = {
    version: '',
    checking: false,
  };
  const mounted = () => host.isConnected;

  /* ---------- 页头 ---------- */
  const backBtn = button('← 返回设置', 'btn btn-ghost btn-sm', () => {
    const router = window.Yunx && window.Yunx.router;
    if (router && typeof router.back === 'function') router.back('settings');
    else if (router && typeof router.go === 'function') router.go('settings');
  });
  host.append(pageHead('关于', '版本信息、检查更新与开源许可', backBtn));

  /* ---------- 应用信息 ---------- */
  const hero = el('div', 'card stack');

  const heroTop = el('div', 'row');
  const logo = document.createElement('img');
  logo.src = 'assets/logos/app.png';
  logo.alt = 'YunXi';
  logo.style.cssText = 'flex:none;width:46px;height:46px;border-radius:14px;object-fit:contain;';

  const titleBox = el('div', 'grow');
  const appName = el('div', null, 'YunXi');
  appName.style.cssText = 'font-size:17px;font-weight:600;';
  const versionEl = el('div', 'hint', '版本读取中…');
  titleBox.append(appName, versionEl, hint('网盘分享链接解析与多线程下载工具（Rust + Tauri 版）'));
  heroTop.append(logo, titleBox);
  hero.append(heroTop);

  const checkBtn = button('检查更新', 'btn', () => checkUpdate());
  hero.append(actionRow(checkBtn));

  // 发现新版本时填充
  const updateResultEl = el('div', 'stack');
  hero.append(updateResultEl);
  host.append(hero);

  /* ---------- 开源与许可 ---------- */
  host.append(el('div', 'section-title', '开源与许可'));
  const licenseCard = el('div', 'card stack');
  licenseCard.append(
    hint(
      'YunXi 以 GNU Affero 通用公共许可证第 3 版（AGPL-3.0）开源发布，' +
        '移植并重写自 CYQawa/YunX（Android，AGPL-3.0）。本版本为第三方维护的桌面重写版，' +
        '非原项目官方发布，上游代码版权归原作者所有。你可以自由使用、修改和分发本程序，' +
        '但修改后的程序在通过网络提供服务时，也必须以 AGPL-3.0 公开源代码。',
    ),
  );
  licenseCard.append(
    actionRow(
      button('项目主页', 'btn btn-outline btn-sm', () => openUrl(REPO_URL)),
      button('上游 YunX（Android）', 'btn btn-outline btn-sm', () => openUrl(UPSTREAM_URL)),
      button('AGPL-3.0 许可全文', 'btn btn-outline btn-sm', () => openUrl(LICENSE_URL)),
    ),
  );
  host.append(licenseCard);

  /* ---------- 数据与隐私 ---------- */
  host.append(el('div', 'section-title', '数据与隐私'));
  const privacyCard = el('div', 'card stack');
  privacyCard.append(
    hint(
      '所有网盘账号凭证、下载任务与设置都只保存在本机，不会上传到任何服务器。' +
        '登录窗口里的账号密码直接提交给对应网盘官方页面，本程序不读取、不保存明文密码。',
    ),
  );
  host.append(privacyCard);

  /* ---------- 免责声明 ---------- */
  host.append(el('div', 'section-title', '免责声明'));
  const disclaimerCard = el('div', 'card stack');
  disclaimerCard.append(
    hint(
      '本程序仅供个人学习与技术交流使用。请遵守各网盘平台的服务条款与当地法律法规，' +
        '并自行承担使用风险；请勿用于任何侵犯他人权益的用途。',
    ),
  );
  host.append(disclaimerCard);

  /* ---------- 页脚 ---------- */
  const footer = hint('YunXi · Rust + Tauri · AGPL-3.0');
  footer.style.textAlign = 'center';
  footer.style.padding = '6px 0 4px';
  host.append(footer);

  /* ===================== 版本 ===================== */
  async function loadVersion() {
    try {
      const version = await invoke('ping');
      if (!mounted()) return;
      state.version = String(version || '').replace(/^v/i, '');
      versionEl.textContent = state.version ? `版本 v${state.version}` : '版本未知';
    } catch (_) {
      if (!mounted()) return;
      versionEl.textContent = '版本未知（后端未连接）';
    }
  }

  /* ===================== 检查更新 ===================== */
  async function checkUpdate() {
    if (state.checking) return;
    state.checking = true;
    checkBtn.disabled = true;
    checkBtn.innerHTML = '<span class="spinner"></span>检查中…';
    updateResultEl.replaceChildren();
    try {
      const result = await invoke('check_update');
      if (!mounted()) return;
      if (result && result.has_update) {
        renderUpdate(result);
      } else {
        const current = (result && result.current) || state.version;
        toast(`已是最新版本${current ? '（v' + String(current).replace(/^v/i, '') + '）' : ''}`, 'success');
      }
    } catch (err) {
      toast('检查更新失败：' + errText(err), 'error');
    } finally {
      state.checking = false;
      if (mounted()) {
        checkBtn.disabled = false;
        checkBtn.textContent = '检查更新';
      }
    }
  }

  function renderUpdate(result) {
    updateResultEl.replaceChildren();
    const box = el('div', 'card card-flat stack');
    const tag = String(result.tag || '新版本');
    const title = el('div', null, `发现新版本 ${tag}`);
    title.style.cssText = 'font-size:13px;font-weight:600;color:var(--primary);';
    box.append(title);

    const current = String(result.current || state.version || '').replace(/^v/i, '');
    box.append(hint(current ? `当前版本 v${current} → 最新版本 ${tag}` : `最新版本 ${tag}`));

    const notes = String(result.body || '').trim();
    const notesEl = el('div', notes ? 'hint' : 'hint', notes || '这个版本没有填写更新说明。');
    notesEl.style.whiteSpace = 'pre-wrap';
    notesEl.style.maxHeight = '220px';
    notesEl.style.overflowY = 'auto';
    notesEl.style.userSelect = 'text';
    box.append(notesEl);

    const setupUrl = String(result.setup_url || '');
    const openBtn = button('打开发布页', 'btn btn-sm btn-ghost', () => openUrl(result.html_url));
    openBtn.disabled = !result.html_url;
    const updateBtn = button('立即更新', 'btn btn-sm', async () => {
      if (!setupUrl) {
        toast('该版本没有提供安装包，请从发布页手动下载', 'error');
        return;
      }
      updateBtn.disabled = true;
      updateBtn.innerHTML = '<span class="spinner"></span>下载安装中…';
      const tip = hint('正在下载新版本并静默安装，完成后会自动重启…');
      box.append(tip);
      try {
        await invoke('update_apply', { url: setupUrl });
        // 后端会退出当前进程并启动新版本；这里通常不会继续执行
      } catch (err) {
        tip.remove();
        updateBtn.disabled = false;
        updateBtn.textContent = '立即更新';
        toast('升级失败：' + errText(err), 'error');
      }
    });
    updateBtn.disabled = !setupUrl;
    if (!setupUrl) updateBtn.title = '该版本未提供安装包';
    box.append(actionRow(updateBtn, openBtn));
    updateResultEl.append(box);
  }

  /* ===================== 启动 ===================== */
  loadVersion();
}

window.Yunx.router.register('about', renderAbout);
