const invoke = window.__TAURI__?.core?.invoke;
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

async function parse() {
  setErr('');
  const link = $('link').value.trim();
  const cookie = $('cookie').value.trim();
  if (!link) { setErr('请先粘贴链接'); return; }
  $('list').innerHTML = '';
  $('go').disabled = true;
  try {
    if (link.includes('github.com')) {
      setStatus('解析 GitHub…');
      const f = await invoke('github_parse', { url: link });
      renderGithub(f);
    } else {
      setStatus('获取文件列表…');
      const files = await invoke('quark_list', { shareUrl: link, cookie });
      renderQuark(files);
    }
    setStatus('');
  } catch (e) {
    setErr(String(e));
    setStatus('');
  } finally {
    $('go').disabled = false;
  }
}

function renderGithub(f) {
  const box = document.createElement('div');
  box.className = 'file';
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
  if (!files.length) { setErr('分享里没有文件'); return; }
  for (const f of files) {
    const box = document.createElement('div');
    box.className = 'file';
    box.innerHTML = '<div><div class="name">' + f.file_name + '</div>' +
      '<div class="meta">' + (f.dir ? '目录' : fmtSize(f.size)) + '</div></div>';
    $('list').appendChild(box);
  }
}

$('go').onclick = parse;

// 启动自检：前端加载后 ping 一次后端，证明 JS → invoke → Rust 链路可用
(async () => {
  if (!invoke) {
    setErr('未检测到 Tauri 运行时（请用桌面版打开）');
    $('go').disabled = true;
    return;
  }
  try {
    const v = await invoke('ping');
    setStatus('后端已连接 v' + v);
  } catch (e) {
    setErr('后端连接失败: ' + String(e));
  }
})();