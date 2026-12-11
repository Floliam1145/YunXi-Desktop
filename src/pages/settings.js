/*
 * 设置页：一级入口列表（分类）→ 点击进入二级明细页（对齐原版 SettingsScreen 的两级结构）。
 *
 * 分区（对齐原版 SettingsSection）：
 *   下载     —— 引擎 / 线程数 / 保存目录
 *   网络     —— GitHub 镜像 / GitHub Token
 *   外观     —— 主题色 / 深浅色
 *   数据与日志 —— 数据目录说明
 *   通用     —— 下载引擎状态（aria2 / gopeed）与一键准备
 *   关于与更新 —— 跳转关于页
 *
 * 依赖 app.js 全局能力：Yunx.invoke / router / ui.toast / state.settings / setSetting
 */
'use strict';

const SETTINGS = (() => {
  const { invoke, router, ui, state } = window.Yunx;

  const THEME_COLORS = [
    { hex: '#6750A4', name: '紫' },
    { hex: '#006A6A', name: '青' },
    { hex: '#7D5260', name: '玫瑰' },
    { hex: '#4A5C92', name: '蓝灰' },
  ];

  /** 一级分区定义（对齐原版 SettingsSection） */
  const SECTIONS = [
    { id: 'download', title: '下载', summary: '引擎部署 · 线程数 · 保存目录' },
    { id: 'network', title: '网络', summary: 'GitHub 镜像 · Token' },
    { id: 'appearance', title: '外观', summary: '主题色 · 深浅色' },
    { id: 'datalog', title: '数据与日志', summary: '数据目录 · 任务数据' },
    { id: 'about', title: '关于与更新', summary: '版本 · 更新检查 · 开源许可' },
  ];

  const view = {
    host: null,
    section: null, // null = 一级页
    animate: null, // 'in' | 'out' | null（只在切换时播一次）
    engine: { aria2: null, gopeed: null },
    busy: {},
    threads: 8,
    saveDir: '',
    mirrorPrefix: '',
    githubToken: '',
    themeColor: '#6750A4',
    theme: 'dark',
  };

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
  function settings() {
    return state.settings || {};
  }
  function sectionLabel(text) {
    return el('div', 'section-title', text);
  }
  function fieldRow(title, subtitle) {
    const wrap = el('div', 'field');
    wrap.append(el('div', 'field-label', title));
    if (subtitle) wrap.append(el('div', 'hint', subtitle));
    return wrap;
  }
  function segmented(options, initial, onChange) {
    const box = el('div', 'segmented');
    let current = initial;
    options.forEach((opt) => {
      const b = button(opt.label, 'seg' + (opt.value === current ? ' seg-active' : ''), () => {
        current = opt.value;
        [...box.children].forEach((c, i) => c.classList.toggle('seg-active', options[i].value === current));
        onChange(opt.value);
      });
      box.append(b);
    });
    return box;
  }
  function colorPicker(options, initial, onChange) {
    const box = el('div', 'chips');
    options.forEach((opt) => {
      const swatch = button('', 'swatch' + (opt.hex.toLowerCase() === String(initial).toLowerCase() ? ' swatch-active' : ''), () => {
        [...box.children].forEach((c, i) => {
          c.classList.toggle('swatch-active', options[i].hex.toLowerCase() === opt.hex.toLowerCase());
        });
        onChange(opt.hex);
      });
      swatch.style.background = opt.hex;
      swatch.title = opt.name;
      box.append(swatch);
    });
    return box;
  }

  async function setSetting(key, value) {
    try {
      const updated = await window.Yunx.setSetting(key, value);
      if (updated && typeof updated === 'object') {
        state.settings = { ...(state.settings || {}), ...updated };
      }
      return true;
    } catch (err) {
      toast('保存设置失败：' + errText(err), 'error');
      return false;
    }
  }

  /* ---------------- 引擎 ---------------- */
  async function loadEngines() {
    try {
      const st = await invoke('engine_status');
      view.engine = st || {};
    } catch (_) {
      view.engine = {};
    }
    render();
  }

  async function engineAction(engine, action) {
    const key = engine + ':' + action;
    if (view.busy[key]) return;
    view.busy[key] = true;
    render();
    try {
      if (action === 'prepare') {
        toast('正在准备 ' + engine + '（下载/校验/解压）…', 'info', 4000);
        await invoke('engine_prepare', { engine });
        toast(engine + ' 已就绪', 'success');
      } else if (action === 'start') {
        await invoke('engine_start', { engine });
        toast(engine + ' 已启动', 'success');
      } else if (action === 'stop') {
        await invoke('engine_stop', { engine });
        toast(engine + ' 已停止', 'info');
      }
    } catch (err) {
      toast(engine + ' 操作失败：' + errText(err), 'error', 5000);
    } finally {
      view.busy[key] = false;
      await loadEngines();
    }
  }

  /* ---------------- 渲染 ---------------- */
  function render() {
    const host = view.host;
    if (!host || !host.isConnected) return;
    host.replaceChildren();

    if (view.section) {
      renderSection(host, view.section);
    } else {
      renderIndex(host);
    }
  }

  function renderIndex(host) {
    const wrap = el('div');
    if (view.animate === 'out') {
      wrap.classList.add('index-enter');
      view.animate = null;
    }
    host.append(wrap);
    const head = el('div', 'page-head');
    const box = el('div', 'grow');
    box.append(el('h1', 'page-title', '设置'));
    box.append(el('div', 'page-sub', '按分类进入对应设置项'));
    head.append(box);
    wrap.append(head);

    const list = el('div', 'stack');
    SECTIONS.forEach((section) => {
      const card = el('div', 'list-row clickable settings-entry');
      const main = el('div', 'list-row-main');
      main.append(el('div', 'list-row-title', section.title));
      main.append(el('div', 'list-row-sub', section.summary));
      card.append(main);
      const arrow = el('div', 'settings-arrow', '›');
      card.append(arrow);
      card.addEventListener('click', () => {
        if (section.id === 'about') {
          router.go('about');
          return;
        }
        view.section = section.id;
        view.animate = 'in';
        render();
      });
      list.append(card);
    });
    wrap.append(list);
  }

  function sectionHead(host, title, subtitle) {
    const head = el('div', 'browse-head');
    const back = button('', 'icon-btn', () => {
      view.section = null;
      view.animate = 'out';
      render();
    });
    back.innerHTML = '<svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="15 18 9 12 15 6"></polyline></svg>';
    back.title = '返回设置';
    const box = el('div', 'grow');
    box.append(el('div', 'browse-title', title));
    if (subtitle) box.append(el('div', 'browse-sub', subtitle));
    head.append(back, box);
    host.append(head);
  }

  function renderSection(host, sectionId) {
    const section = SECTIONS.find((s) => s.id === sectionId);
    const wrap = el('div', 'section-wrap');
    if (view.animate === 'in') {
      wrap.classList.add('section-enter');
      view.animate = null;
    }
    host.append(wrap);
    sectionHead(wrap, section ? section.title : '设置', section ? section.summary : '');

    const card = el('div', 'card stack');
    wrap.append(card);

    if (sectionId === 'download') {
      // —— 引擎选择：一个概念，选中哪个引擎下面就是哪个的详情 ——
      card.append(sectionLabel('下载引擎'));
      const engineStatusText = (id) => {
        if (id === 'builtin') return '内置';
        const st = view.engine[id] || {};
        if (!st.installed) return '未安装';
        return st.running ? '运行中' : '已装';
      };
      card.append(
        segmented(
          [
            { label: '内置分片（' + engineStatusText('builtin') + '）', value: 'builtin' },
            { label: 'Aria2（' + engineStatusText('aria2') + '）', value: 'aria2' },
            { label: 'Gopeed（' + engineStatusText('gopeed') + '）', value: 'gopeed' },
          ],
          String(settings().engine || 'builtin'),
          async (v) => {
            await setSetting('engine', v);
            render();
          }
        )
      );

      const current = String(settings().engine || 'builtin');
      const currentLabel = current === 'builtin' ? '内置分片引擎' : current === 'aria2' ? 'Aria2' : 'Gopeed';
      const currentState = (() => {
        if (current === 'builtin') return '内置（无需部署）';
        const st = view.engine[current] || {};
        if (!st.installed) return '未安装（使用前需一键准备）';
        return st.running ? '运行中' : '已安装（未启动）';
      })();
      const nowRow = el('div', 'row');
      nowRow.append(el('span', 'badge badge-ok', '当前使用'));
      nowRow.append(el('span', 'list-row-sub', currentLabel + ' · ' + currentState));
      card.append(nowRow);
      const ENGINE_DETAILS = {
        builtin: {
          desc: '内置分片引擎：Range 多线程 + 写后校验，服务器不支持 Range 时自动回退单流。无需部署，开箱即用。',
        },
        aria2: {
          desc: 'Aria2：独立的多线程下载引擎（JSON-RPC 控制，随机端口 + 访问令牌），支持多连接与断点续传，适合大文件。',
        },
        gopeed: {
          desc: 'Gopeed：现代下载库（REST API 控制），支持多协议，可作为备用引擎。',
        },
      };
      const detail = ENGINE_DETAILS[current];
      const box = el('div', 'card-flat stack engine-card');
      const top = el('div', 'row-between');
      const nameBox = el('div', 'grow');
      const titleRow = el('div', 'row');
      titleRow.append(el('div', 'list-row-title', current === 'builtin' ? '内置分片引擎' : current === 'aria2' ? 'Aria2' : 'Gopeed'));
      titleRow.append(el('span', 'badge badge-ok', '当前使用中'));
      if (current !== 'builtin') {
        const st = view.engine[current] || {};
        if (st.installed) titleRow.append(el('span', 'badge badge-ok', '已安装'));
        else titleRow.append(el('span', 'badge', '未安装'));
        if (st.running) titleRow.append(el('span', 'badge badge-ok', '运行中'));
      }
      nameBox.append(titleRow);
      if (current === 'builtin') {
        nameBox.append(el('div', 'list-row-sub', '无需部署'));
      } else {
        const st = view.engine[current] || {};
        nameBox.append(el('div', 'list-row-sub', st.installed ? '版本 ' + (st.version || '未知') : '尚未部署'));
      }
      top.append(nameBox);
      const actions = el('div', 'row');
      if (current !== 'builtin') {
        const st = view.engine[current] || {};
        const busyKey = current + ':prepare';
        if (!st.installed) {
          const b = button(view.busy[busyKey] ? '准备中…' : '一键准备', 'btn btn-sm', () => engineAction(current, 'prepare'));
          if (view.busy[busyKey]) b.disabled = true;
          actions.append(b);
        } else {
          if (st.running) actions.append(button('停止', 'btn btn-sm btn-outline', () => engineAction(current, 'stop')));
          else actions.append(button('启动', 'btn btn-sm', () => engineAction(current, 'start')));
          actions.append(button(view.busy[busyKey] ? '更新中…' : '检查更新', 'btn btn-sm btn-ghost', () => engineAction(current, 'prepare')));
        }
      }
      top.append(actions);
      box.append(top);
      box.append(el('div', 'hint', detail.desc));
      if (current !== 'builtin') {
        const st = view.engine[current] || {};
        if (st.path) {
          const pathLine = el('div', 'engine-path');
          pathLine.textContent = '路径：' + st.path;
          pathLine.title = st.path;
          box.append(pathLine);
        }
      }
      card.append(box);
      card.append(el('div', 'hint', '下载页/解析页会使用这里选中的引擎；aria2/gopeed 未安装时可一键部署（GitHub 下载 → sha256 校验 → 解压）。'));

      card.append(el('div', 'divider'));
      card.append(sectionLabel('线程数'));
      // 对数滑块 + 数字输入：滑块全程细腻（每拖一格翻倍），输入框可精确填 1~2048
      const MAX_THREADS = 2048;
      let threadVal = Math.max(1, Math.min(MAX_THREADS, Number(settings().threads || 8)));
      const logger = (n) => Math.log2(Math.max(1, n)); // 1..2048 -> 0..11
      const pctOf = (n) => (logger(n) / logger(MAX_THREADS)) * 100;
      const threadOf = (pct) => Math.round(Math.pow(2, (pct / 100) * logger(MAX_THREADS)));

      const threadRow = el('div', 'thread-row');
      threadRow.append(el('span', 'hint', '少'));
      const slider = document.createElement('input');
      slider.type = 'range';
      slider.min = '0';
      slider.max = '100';
      slider.step = '0.1';
      slider.className = 'thread-slider';
      const numInput = document.createElement('input');
      numInput.type = 'number';
      numInput.min = '1';
      numInput.max = String(MAX_THREADS);
      numInput.className = 'input thread-num';
      numInput.value = String(threadVal);
      threadRow.append(slider, el('span', 'hint', '多'), numInput, el('span', 'hint', '线程'));

      const updateFill = (pct) => slider.style.setProperty('--fill', pct.toFixed(1) + '%');
      const syncFromValue = (n) => {
        threadVal = Math.max(1, Math.min(MAX_THREADS, Math.round(Number(n) || 1)));
        numInput.value = String(threadVal);
        const pct = pctOf(threadVal);
        slider.value = String(pct);
        updateFill(pct);
        [...preset.children].forEach((c) => c.classList.toggle('chip-primary', Number(c.dataset.n) === threadVal));
      };
      const preset = el('div', 'chips');
      [8, 16, 32, 64, 128, 256, 512, 1024, 2048].forEach((n) => {
        const b = button(String(n), 'chip chip-outline', () => {
          syncFromValue(n);
          setSetting('threads', String(threadVal));
        });
        b.dataset.n = String(n);
        preset.append(b);
      });

      slider.addEventListener('input', () => {
        const n = threadOf(Number(slider.value));
        numInput.value = String(n);
        updateFill(Number(slider.value));
        [...preset.children].forEach((c) => c.classList.toggle('chip-primary', Number(c.dataset.n) === n));
      });
      slider.addEventListener('change', () => {
        threadVal = threadOf(Number(slider.value));
        setSetting('threads', String(threadVal));
      });
      numInput.addEventListener('change', () => {
        syncFromValue(numInput.value);
        setSetting('threads', String(threadVal));
      });
      syncFromValue(threadVal);
      card.append(threadRow);
      card.append(preset);
      card.append(el('div', 'hint', '滑块按对数刻度（每拖一格翻倍），最多 2048；也可在右侧数字框直接输入精确值。建议 8~64，超大值仅适合极大带宽。'));
      card.append(el('div', 'divider'));
      card.append(sectionLabel('保存目录'));
      const dirRow = el('div', 'row');
      const input = el('input', 'input');
      input.placeholder = '留空使用系统临时目录';
      input.value = String(view.saveDir || settings().save_dir || '');
      input.addEventListener('change', () => {
        setSetting('save_dir', input.value.trim());
      });
      dirRow.append(input);
      const pickBtn = button('选择…', 'btn btn-sm btn-outline', async () => {
        try {
          let picked = null;
          if (window.__TAURI__ && window.__TAURI__.dialog && window.__TAURI__.dialog.open) {
            picked = await window.__TAURI__.dialog.open({ directory: true, multiple: false });
          } else {
            picked = await invoke('pick_directory');
          }
          if (picked) {
            input.value = String(picked);
            await setSetting('save_dir', String(picked));
            toast('保存目录已更新', 'success');
          }
        } catch (err) {
          toast('选择目录失败：' + errText(err), 'error');
        }
      });
      dirRow.append(pickBtn);
      card.append(dirRow);
      card.append(el('div', 'hint', '留空则下载到系统临时目录下的 yunx-rs。'));

      card.append(el('div', 'divider'));
      card.append(sectionLabel('夸克免转存下载'));
      const noSaveRow = el('div', 'row-between');
      const noSaveLeft = el('div', 'grow');
      noSaveLeft.append(el('div', 'list-row-title', '免转存获取下载链接'));
      noSaveLeft.append(el('div', 'list-row-sub', '直接换下载直链，不把文件转存进你的网盘（推荐）'));
      noSaveRow.append(noSaveLeft);
      const noSaveToggle = button('', 'switch', () => {});
      noSaveToggle.setAttribute('role', 'switch');
      const syncNoSave = (on) => {
        noSaveToggle.classList.toggle('on', on);
        noSaveToggle.setAttribute('aria-checked', on ? 'true' : 'false');
      };
      let noSaveOn = String(settings().quark_no_save_download || 'true') !== 'false';
      syncNoSave(noSaveOn);
      noSaveToggle.addEventListener('click', async () => {
        noSaveOn = !noSaveOn;
        syncNoSave(noSaveOn);
        await setSetting('quark_no_save_download', noSaveOn ? 'true' : 'false');
      });
      noSaveRow.append(noSaveToggle);
      card.append(noSaveRow);
      card.append(el('div', 'hint', '关闭后改为「转存到临时目录再取链」；若转存失败，下载时会提示是否改用免转存。'));
    } else if (sectionId === 'network') {
      card.append(sectionLabel('GitHub 镜像前缀'));
      const mirror = el('input', 'input');
      mirror.placeholder = '留空使用内置镜像（https://cdn.gh-proxy.org/）';
      mirror.value = String(view.mirrorPrefix || settings().mirror_prefix || '');
      mirror.addEventListener('change', () => setSetting('mirror_prefix', mirror.value.trim()));
      card.append(mirror);
      card.append(el('div', 'hint', '用于更新检查/引擎下载直连失败时的兜底加速。'));
      card.append(el('div', 'divider'));
      card.append(sectionLabel('GitHub Token'));
      const token = el('input', 'input');
      token.type = 'password';
      token.placeholder = '可选：填写后提高 GitHub API 限额（60 → 5000 次/小时）';
      token.value = String(view.githubToken || settings().github_token || '');
      token.addEventListener('change', () => setSetting('github_token', token.value.trim()));
      card.append(token);
    } else if (sectionId === 'appearance') {
      card.append(sectionLabel('主题色'));
      card.append(
        colorPicker(THEME_COLORS, view.themeColor || settings().theme_color || '#6750A4', (hex) => {
          setSetting('theme_color', hex);
        })
      );
      card.append(el('div', 'divider'));
      card.append(sectionLabel('深浅模式'));
      card.append(
        segmented(
          [
            { label: '跟随系统', value: 'auto' },
            { label: '深色', value: 'dark' },
            { label: '浅色', value: 'light' },
          ],
          String(settings().theme || 'dark'),
          (v) => setSetting('theme', v)
        )
      );
    } else if (sectionId === 'datalog') {
      card.append(sectionLabel('数据目录'));
      card.append(el('div', 'hint', '任务与账号数据保存在：'));
      card.append(el('div', 'list-row-sub', '%LOCALAPPDATA%\\yunx-rs\\（tasks.json / accounts.json / settings.json）'));
      card.append(button('打开数据目录', 'btn btn-sm btn-outline', () => {
        invoke('open_data_dir').catch((err) => toast('打开失败：' + errText(err), 'error'));
      }));
      card.append(el('div', 'divider'));
      card.append(sectionLabel('任务数据'));
      card.append(el('div', 'hint', '下载任务在「下载」页管理：可暂停、继续、重试、删除（删除不影响已保存的文件）。'));
    }
  }

  /* ---------------- 页面入口 ---------------- */
  function renderSettings(host) {
    view.host = host;
    // 同步一次设置缓存
    const s = settings();
    view.themeColor = s.theme_color;
    view.theme = s.theme;
    view.threads = s.threads;
    view.saveDir = s.save_dir;
    view.mirrorPrefix = s.mirror_prefix;
    view.githubToken = s.github_token;
    render();
    if (!view.engine || (!view.engine.aria2 && !view.engine.gopeed)) loadEngines();
  }

  router.register('settings', renderSettings);
  return { renderSettings };
})();
