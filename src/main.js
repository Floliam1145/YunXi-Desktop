const invoke = window.__TAURI__?.core?.invoke;
const listen = window.__TAURI__?.event?.listen;
const $ = (id) => document.getElementById(id);

function fmtSize(n) {
  if (!n) return '';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0, v = n;
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
  return v.toFixed(1) + ' ' + u[i];
}

function setStatus(t) { $('status').textContent = t || ''; }
function setErr(t) { $('err').textContent = t || ''; }

// 目录导航状态：curPdir 当前目录 fid，dirStack 面包屑（名字栈）
let curPdir = '0';
const dirStack = [];

async function watchProgress() {
  if (!listen) return;
  await listen('download-progress', (e) => {
    const { file_name, downloaded, total } = e.payload || {};
    if (!file_name) return;
    const row = document.querySelector(`[data-file="${CSS.escape(file_name)}"]`);
    if (!row) return;
    let bar = row.querySelector('.bar');
    if (!bar) {
      bar = document.createElement('div');
      bar.className = 'bar';
      bar.innerHTML = '<div class="fill"></div><span class="pct"></span>';
      row.appendChild(bar);
    }
    const fill = bar.querySelector('.fill');
    const pct = bar.querySelector('.pct');
    if (total && total > 0) {
      const p = Math.min(100, (downloaded * 100) / total);
      fill.style.width = p.toFixed(1) + '%';
      pct.textContent = p.toFixed(1) + '% · ' + fmtSize(downloaded) + ' / ' + fmtSize(total);
    } else {
      fill.style.width = '100%';
      fill.style.opacity = '.4';
      pct.textContent = fmtSize(downloaded);
    }
  });
}

function currentLink() { return $('link').value.trim(); }
function currentCookie() { return $('cookie').value.trim(); }

function renderBreadcrumb() {
  const crumb = $('crumb');
  if (!dirStack.length) { crumb.style.display = 'none'; return; }
  crumb.style.display = 'flex';
  $('crumb-path').textContent = dirStack.map((d) => d.name).join(' / ');
}

async function loadDir(pdir, name) {
  setErr('');
  $('list').innerHTML = '';
  $('go').disabled = true;
  setStatus('获取文件列表…');
  try {
    const files = await invoke('quark_list', {
      shareUrl: currentLink(),
      cookie: currentCookie(),
      pdirFid: pdir,
    });
    curPdir = pdir;
    if (name) dirStack.push({ name, fid: pdir });
    renderBreadcrumb();
    renderQuark(files);
    setStatus('');
  } catch (e) {
    setErr(String(e));
    setStatus('');
  } finally {
    $('go').disabled = false;
  }
}

async function parse() {
  setErr('');
  const link = currentLink();
  if (!link) { setErr('请先粘贴链接'); return; }
  $('list').innerHTML = '';
  dirStack.length = 0;
  curPdir = '0';
  renderBreadcrumb();
  $('go').disabled = true;
  try {
    if (link.includes('github.com')) {
      setStatus('解析 GitHub…');
      const f = await invoke('github_parse', { url: link });
      renderGithub(f);
      setStatus('');
      return;
    }
    await loadDir('0', '');
  } finally {
    $('go').disabled = false;
  }
}

function renderGithub(f) {
  const box = document.createElement('div');
  box.className = 'file';
  box.dataset.file = f.file_name;
  box.innerHTML = '<div><div class="name">' + f.file_name + '</div>' +
    '<div class="meta">GitHub 直链</div></div>';
  const btn = document.createElement('button');
  btn.textContent = '下载';
  btn.onclick = async () => {
    btn.disabled = true; btn.textContent = '下载中…';
    try {
      const path = await invoke('download', { url: f.url, fileName: f.file_name, headers: [] });
      btn.textContent = '已完成'; setStatus('保存到 ' + path);
    } catch (e) { btn.disabled = false; btn.textContent = '下载'; setErr(String(e)); }
  };
  box.appendChild(btn);
  $('list').appendChild(box);
}

function renderQuark(files) {
  if (!files.length) { setErr('这个目录是空的'); return; }
  files.forEach((f, idx) => {
    const box = document.createElement('div');
    box.className = 'file';
    box.dataset.file = f.file_name;
    box.innerHTML = '<div><div class="name">' + f.file_name + '</div>' +
      '<div class="meta">' + (f.dir ? '目录' : fmtSize(f.size)) + '</div></div>';
    if (f.dir) {
      const btn = document.createElement('button');
      btn.textContent = '进入';
      btn.onclick = () => loadDir(f.fid, f.file_name);
      box.appendChild(btn);
    } else {
      const btn = document.createElement('button');
      btn.textContent = '下载';
      btn.onclick = async () => {
        btn.disabled = true; btn.textContent = '转存中…';
        try {
          const path = await invoke('quark_transfer', {
            shareUrl: currentLink(),
            cookie: currentCookie(),
            pdirFid: curPdir,
            fileIndex: idx,
            saveDir: '',
            useAria2: ($('engine').value === 'aria2'),
          });
          btn.textContent = '已完成';
          setStatus('保存到 ' + path);
        } catch (e) {
          btn.disabled = false; btn.textContent = '下载'; setErr(String(e));
        }
      };
      box.appendChild(btn);
    }
    $('list').appendChild(box);
  });
}

$('go').onclick = parse;
$('up').onclick = () => {
  if (!dirStack.length) return;
  dirStack.pop();
  const pdir = dirStack.length ? dirStack[dirStack.length - 1].fid : '0';
  renderBreadcrumb();
  loadDir(pdir, null);
};

// 启动自检：前端加载后 ping 一次后端，证明 JS → invoke → Rust 链路可用
(async () => {
  if (!invoke) {
    setErr('未检测到 Tauri 运行时（请用桌面版打开）');
    $('go').disabled = true;
    return;
  }
  watchProgress();
  try {
    const v = await invoke('ping');
    setStatus('后端已连接 v' + v);
  } catch (e) {
    setErr('后端连接失败: ' + String(e));
  }
})();
