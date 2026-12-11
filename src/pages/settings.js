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
  /** 绑定文本设置：input 防抖实时保存（400ms）+ blur 兜底，避免"输入后切页/关窗就丢失" */
  function bindTextSetting(input, key, transform) {
    const save = () => setSetting(key, transform(input.value));
    let timer = 0;
    input.addEventListener('input', () => {
      clearTimeout(timer);
      timer = window.setTimeout(save, 400);
    });
    input.addEventListener('blur', () => {
      clearTimeout(timer);
      save();
    });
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
      // —— 引擎：一行三选一，选中项下方一行状态 + 操作 ——
      card.append(sectionLabel('下载引擎'));
      const engineState = (id) => {
        if (id === 'builtin') return '内置';
        const st = view.engine[id] || {};
        if (!st.installed) return '未安装';
        return st.running ? '运行中' : '已安装';
      };
      card.append(
        segmented(
          [
            { label: '内置', value: 'builtin' },
            { label: 'Aria2', value: 'aria2' },
            { label: 'Gopeed', value: 'gopeed' },
          ],
          String(settings().engine || 'builtin'),
          async (v) => {
            await setSetting('engine', v);
            render();
          }
        )
      );
      const ENGINE_DESC = {
        builtin: '内置分片引擎：Range 多线程 + 写后校验，服务器不支持 Range 时自动回退单流，无需部署。',
        aria2: 'Aria2：独立多线程引擎（JSON-RPC 控制），多连接 + 断点续传，适合大文件。',
        gopeed: 'Gopeed：现代下载库（REST API 控制），支持多协议，可作备用引擎。',
      };
      const current = String(settings().engine || 'builtin');
      card.append(el('div', 'hint', ENGINE_DESC[current]));
      if (current === 'builtin') {
        // 内置引擎无需部署，不显示额外状态行
      } else {
        const st = view.engine[current] || {};
        const busyKey = current + ':prepare';
        const row = el('div', 'row-between');
        const info = el('div', 'row');
        info.append(el('span', st.installed ? 'badge badge-ok' : 'badge', engineState(current)));
        if (st.installed) info.append(el('span', 'list-row-sub', 'v' + (st.version || '?')));
        if (st.path) {
          const pathEl = el('span', 'list-row-sub engine-path-inline', st.path);
          pathEl.title = st.path;
          info.append(pathEl);
        }
        row.append(info);
        const btns = el('div', 'row');
        if (!st.installed) {
          const b = button(view.busy[busyKey] ? '准备中…' : '一键准备', 'btn btn-sm', () => engineAction(current, 'prepare'));
          if (view.busy[busyKey]) b.disabled = true;
          btns.append(b);
        } else {
          btns.append(button(st.running ? '停止' : '启动', 'btn btn-sm btn-outline', () => engineAction(current, st.running ? 'stop' : 'start')));
          btns.append(button(view.busy[busyKey] ? '更新中…' : '检查更新', 'btn btn-sm btn-ghost', () => engineAction(current, 'prepare')));
        }
        row.append(btns);
        card.append(row);
      }

      card.append(el('div', 'divider'));
      // —— 线程数：三个引擎各自独立（滑动条范围随引擎）——
      const engineNow = String(settings().engine || 'builtin');
      const threadKey = engineNow === 'aria2' ? 'threads_aria2' : engineNow === 'gopeed' ? 'threads_gopeed' : 'threads_builtin';
      const ENGINE_NAME = { builtin: '内置分片', aria2: 'Aria2', gopeed: 'Gopeed' };
      card.append(sectionLabel('线程数（' + ENGINE_NAME[engineNow] + '）'));
      // 档位：滑块的每一格就是一个线程数档位（2 的幂）
      const LEVELS = engineNow === 'aria2' ? [1, 2, 4, 8, 16] : [1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384];
      const MAX_THREADS = LEVELS[LEVELS.length - 1];
      const nearestLevel = (n) => {
        let best = LEVELS[0];
        for (const l of LEVELS) if (Math.abs(Math.log2(l) - Math.log2(n)) < Math.abs(Math.log2(best) - Math.log2(n))) best = l;
        return best;
      };
      let threadVal = nearestLevel(Math.max(1, Math.min(MAX_THREADS, Number(settings()[threadKey] || (engineNow === 'builtin' ? 8 : 16)))));
      const threadRow = el('div', 'thread-row');
      threadRow.append(el('span', 'hint', '少'));
      const slider = document.createElement('input');
      slider.type = 'range';
      slider.min = '0';
      slider.max = String(LEVELS.length - 1);
      slider.step = '1';
      slider.className = 'thread-slider';
      const numInput = document.createElement('input');
      numInput.type = 'number';
      numInput.min = '1';
      numInput.max = String(MAX_THREADS);
      numInput.className = 'input thread-num';
      threadRow.append(slider, el('span', 'hint', '多'), numInput, el('span', 'hint', '线程'));
      const updateFill = (idx) => slider.style.setProperty('--fill', ((idx / Math.max(1, LEVELS.length - 1)) * 100).toFixed(1) + '%');
      const idxOfValue = (v) => {
        const i = LEVELS.indexOf(nearestLevel(v));
        return i >= 0 ? i : 0;
      };
      const syncFromIndex = (idx) => {
        const i = Math.max(0, Math.min(LEVELS.length - 1, Math.round(idx)));
        threadVal = LEVELS[i];
        numInput.value = String(threadVal);
        slider.value = String(i);
        updateFill(i);
        const presetEl = document.getElementById('thread-presets');
        if (presetEl) {
          [...presetEl.children].forEach((c) => c.classList.toggle('chip-primary', Number(c.dataset.n) === threadVal));
        }
      };
      slider.addEventListener('input', () => syncFromIndex(Number(slider.value)));
      slider.addEventListener('change', () => setSetting(threadKey, String(threadVal)));
      numInput.addEventListener('change', () => {
        threadVal = nearestLevel(Math.max(1, Math.min(MAX_THREADS, Math.round(Number(numInput.value) || 1))));
        syncFromIndex(idxOfValue(threadVal));
        setSetting(threadKey, String(threadVal));
      });
      syncFromIndex(idxOfValue(threadVal));
      card.append(threadRow);
      const preset = el('div', 'chips');
      preset.id = 'thread-presets';
      const presets = engineNow === 'aria2' ? [2, 4, 8, 16] : [8, 16, 64, 256, 1024];
      presets.forEach((n) => {
        const b = button(String(n), 'chip chip-outline', () => {
          syncFromIndex(idxOfValue(n));
          setSetting(threadKey, String(threadVal));
        });
        b.dataset.n = String(n);
        preset.append(b);
      });
      [...preset.children].forEach((c) => c.classList.toggle('chip-primary', Number(c.dataset.n) === threadVal));
      card.append(preset);
      card.append(el('div', 'hint', engineNow === 'aria2' ? 'Aria2 单服务器最多 16 连接；建议 8~16。' : engineNow === 'gopeed' ? 'Gopeed 建议 8~64；过大值收益有限。' : '滑块按对数刻度（每拖一格翻倍），也可直接输入精确值；建议 8~64，超大值仅适合极大带宽。'));

      card.append(el('div', 'divider'));
      // —— 保存目录 ——
      card.append(sectionLabel('保存目录'));
      const dirRow = el('div', 'row');
      const dirInput = el('input', 'input');
      dirInput.placeholder = '留空使用系统临时目录';
      dirInput.value = String(view.saveDir || settings().save_dir || '');
      bindTextSetting(dirInput, 'save_dir', (v) => v.trim());
      const pickBtn = button('选择…', 'btn btn-sm btn-outline', async () => {
        try {
          let picked = null;
          if (window.__TAURI__ && window.__TAURI__.dialog && window.__TAURI__.dialog.open) {
            picked = await window.__TAURI__.dialog.open({ directory: true, multiple: false });
          } else {
            picked = await invoke('pick_directory');
          }
          if (picked) {
            dirInput.value = String(picked);
            await setSetting('save_dir', String(picked));
            toast('保存目录已更新', 'success');
          }
        } catch (err) {
          toast('选择目录失败：' + errText(err), 'error');
        }
      });
      dirRow.append(dirInput, pickBtn);
      card.append(dirRow);
      card.append(el('div', 'hint', '留空则下载到系统临时目录。'));

      card.append(el('div', 'divider'));
      // —— 夸克免转存 ——
      card.append(sectionLabel('夸克免转存下载'));
      const noSaveRow = el('div', 'row-between');
      const noSaveLeft = el('div', 'grow');
      noSaveLeft.append(el('div', 'list-row-title', '免转存获取下载链接'));
      noSaveLeft.append(el('div', 'list-row-sub', '直接换直链，不写入你的网盘（推荐）'));
      noSaveRow.append(noSaveLeft);
      const noSaveToggle = button('', 'switch', () => {});
      noSaveToggle.setAttribute('role', 'switch');
      const syncNoSave = (on) => {
        noSaveToggle.classList.toggle('on', on);
        noSaveToggle.setAttribute('aria-checked', on ? 'true' : 'false');
      };
      let noSaveOn = String(settings().quark_no_save_download || 'false') === 'true';
      syncNoSave(noSaveOn);
      noSaveToggle.addEventListener('click', async () => {
        noSaveOn = !noSaveOn;
        syncNoSave(noSaveOn);
        await setSetting('quark_no_save_download', noSaveOn ? 'true' : 'false');
      });
      noSaveRow.append(noSaveToggle);
      card.append(noSaveRow);
    } else if (sectionId === 'network') {
      card.append(sectionLabel('GitHub 镜像前缀'));
      const mirror = el('input', 'input');
      mirror.placeholder = '留空使用内置镜像（https://cdn.gh-proxy.org/）';
      mirror.value = String(view.mirrorPrefix || settings().mirror_prefix || '');
      bindTextSetting(mirror, 'mirror_prefix', (v) => v.trim());
      card.append(mirror);
      card.append(el('div', 'hint', '用于更新检查/引擎下载直连失败时的兜底加速。'));
      card.append(el('div', 'divider'));
      card.append(sectionLabel('GitHub Token'));
      const token = el('input', 'input');
      token.type = 'password';
      token.placeholder = '可选：填写后提高 GitHub API 限额（60 → 5000 次/小时）';
      token.value = String(view.githubToken || settings().github_token || '');
      bindTextSetting(token, 'github_token', (v) => v.trim());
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
      card.append(el('div', 'list-row-sub', '账号、设置与任务数据保存在本机用户目录（升级版本不会丢失）'));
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
