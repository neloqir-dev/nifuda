// Nifuda の画面。
// 進み具合は既にある要素の値だけを書き換え、作り直さない（重くしないため）。

if (!window.__TAURI__) {
  // アプリの外（ブラウザでの見た目確認）では、見本の動きを差し込む
  await import('./dev-mock.js');
}
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);

/** 要素を作る。文字は必ず textContent で入れる（相手から届く名前を HTML として解釈しない）。 */
function h(tag, attrs, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (k === 'class') el.className = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (v !== false && v != null) el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children) {
    if (c == null || c === false) continue;
    el.append(c.nodeType ? c : document.createTextNode(String(c)));
  }
  return el;
}

function size(bytes) {
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let v = bytes;
  let i = -1;
  do { v /= 1024; i++; } while (v >= 1024 && i < units.length - 1);
  return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
}

function eta(seconds) {
  if (!isFinite(seconds) || seconds < 0) return '';
  if (seconds < 60) return `あと${Math.max(1, Math.round(seconds))}秒`;
  if (seconds < 3600) return `あと${Math.round(seconds / 60)}分`;
  return `あと${Math.floor(seconds / 3600)}時間${Math.round((seconds % 3600) / 60)}分`;
}

let toastTimer;
function toast(text) {
  const el = $('toast');
  el.textContent = text;
  el.classList.add('on');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove('on'), 2600);
}

function hint(text) {
  $('sendHint').textContent = text || '';
}

// ───────── 送るもの ─────────

/** @type {{path:string,name:string,isDir:boolean,files:number,size:number}[]} */
let cargo = [];

async function addPaths(paths) {
  const fresh = paths.filter((p) => !cargo.some((c) => c.path === p));
  if (!fresh.length) return;
  const described = await invoke('describe_paths', { paths: fresh });
  cargo = cargo.concat(described.filter((d) => !cargo.some((c) => c.path === d.path)));
  renderCargo();
  hint('');
}

function renderCargo() {
  const has = cargo.length > 0;
  $('cargo').hidden = !has;
  $('drop').classList.toggle('compact', has);
  if (!has) return;
  const files = cargo.reduce((n, c) => n + c.files, 0);
  const bytes = cargo.reduce((n, c) => n + c.size, 0);
  $('cargoSum').textContent = `${files}ファイル・${size(bytes)}`;
  $('items').replaceChildren(...cargo.map((c) => h('li', { class: 'item' },
    iconFor(c.isDir),
    h('span', { class: 'item-name', title: c.path }, c.name),
    h('span', { class: 'item-size' }, c.isDir ? `${c.files}件 ${size(c.size)}` : size(c.size)),
    h('button', {
      class: 'item-x', type: 'button', 'aria-label': `${c.name} を外す`,
      onclick: () => { cargo = cargo.filter((x) => x !== c); renderCargo(); },
    }, '×'),
  )));
}

function iconFor(isDir) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 22 22');
  svg.setAttribute('class', 'item-icon');
  svg.setAttribute('aria-hidden', 'true');
  svg.innerHTML = isDir
    ? '<path d="M2 5h7l2 3h9v10H2z" fill="#d6b582" stroke="#1e2a3a" stroke-width="1.6" stroke-linejoin="round"/>'
    : '<path d="M5 2h8l4 4v14H5z" fill="#fbf7ee" stroke="#1e2a3a" stroke-width="1.6" stroke-linejoin="round"/><path d="M13 2v4h4" fill="none" stroke="#1e2a3a" stroke-width="1.6"/>';
  return svg;
}

async function pick(command) {
  const paths = await invoke(command);
  if (paths.length) await addPaths(paths);
  return paths.length > 0;
}

// ───────── 送り先 ─────────

let nearby = [];

function renderNearby() {
  $('nearby').replaceChildren(...nearby.map((d) => h('li', null,
    h('button', { class: 'tag', type: 'button', onclick: () => sendTo('nearby', d.id) },
      h('span', { class: 'tag-to' }, 'TO'),
      h('span', { class: 'tag-name' }, d.name),
      h('span', { class: 'tag-do' }, 'この端末へ送る →'),
    ))));
}

async function sendTo(kind, target) {
  if (!cargo.length) {
    // 先に相手を選んだ場合は、その場でファイルを選んでもらう
    const picked = await pick('pick_files');
    if (!picked) { hint('先に、送るものを選んでください。'); return; }
  }
  try {
    await invoke('send', { kind, target, paths: cargo.map((c) => c.path) });
    cargo = [];
    renderCargo();
    if (kind === 'code') $('codeIn').value = '';
    hint('');
    $('log').scrollIntoView({ behavior: 'smooth', block: 'nearest' });
  } catch (e) {
    hint(String(e));
  }
}

// ───────── 転送の記録 ─────────

const REASONS = {
  declined: '相手が受け取りを断りました。',
  cancelled: '取り消しました。',
  peerCancelled: '相手が中止しました（相手がアプリを閉じた場合も含みます）。',
  unreachable: '相手に繋がりませんでした。相手のアプリが開いているか確かめてください。',
  timeout: '相手の応答がないまま時間が切れました。',
  connectionLost: '途中で接続が切れました。',
  corrupted: '届いた内容が壊れていたため、保存しませんでした。',
  io: 'ファイルの読み書きに失敗しました。',
  badCode: '共有コードが正しくありません。写し間違いがないか確かめてください。',
  nothingToSend: '送れるファイルがありませんでした。',
  busy: '相手に、まだ答えていない申し込みがたまっています。少し待ってから送ってください。',
  protocol: '相手のアプリと版が合いません。両方を最新にしてください。',
};

/** 終わった伝票を残す数。超えた分は古い順に消す。 */
const MAX_OVER = 100;

/** id → 伝票の状態 */
const bills = new Map();

function makeBill(id, incoming, info) {
  const title = info.fileCount > 1
    ? `${info.firstName} ほか${info.fileCount - 1}件`
    : info.firstName;
  const els = {
    name: h('p', { class: 'bill-name', title }, title),
    meta: h('p', { class: 'bill-meta' }),
    state: h('p', { class: 'bill-state' }),
    route: h('div', { class: 'route', hidden: true },
      h('div', { class: 'route-done' }), h('div', { class: 'route-box' })),
    numsLeft: h('span'),
    numsRight: h('span'),
    actions: h('div', { class: 'bill-actions' }),
  };
  els.nums = h('div', { class: 'route-nums', hidden: true }, els.numsLeft, els.numsRight);
  const root = h('li', { class: `bill ${incoming ? 'in' : 'out'}` },
    h('div', { class: 'bill-kind', 'aria-hidden': 'true' }, incoming ? '受' : '送'),
    els.name, els.meta, els.state, els.route, els.nums, els.actions);
  const bill = {
    id, incoming, root, els,
    total: info.total, fileCount: info.fileCount, peer: info.peerName || null,
    over: false, samples: [],
  };
  bills.set(id, bill);
  $('log').prepend(root);
  setMeta(bill);
  return bill;
}

function setMeta(bill) {
  const who = bill.peer
    ? (bill.incoming ? `${bill.peer} から` : `${bill.peer} へ`)
    : (bill.incoming ? '' : '共有コードの相手へ');
  bill.els.meta.textContent = [who, `${bill.fileCount}ファイル`, size(bill.total)].filter(Boolean).join('・');
}

function setState(bill, text, pending) {
  bill.els.state.textContent = text;
  bill.root.classList.toggle('pending', !!pending);
}

function cancelButton(bill, label) {
  return h('button', {
    class: 'btn btn-line btn-sm', type: 'button',
    onclick: () => invoke('cancel', { id: bill.id }),
  }, label);
}

function showRoute(bill) {
  bill.els.route.hidden = false;
  bill.els.nums.hidden = false;
}

function finish(bill, failed, stampText) {
  bill.over = true;
  bill.root.classList.remove('pending', 'asking');
  bill.root.classList.toggle('failed', failed);
  bill.root.append(h('div', { class: 'stamp', 'aria-hidden': 'true' }, stampText));
  $('clearLog').hidden = false;
  // 申し込みと取り消しをくり返されても、記録が増え続けないようにする
  const over = [...bills.values()].filter((b) => b.over);
  for (const old of over.slice(0, -MAX_OVER)) { old.root.remove(); bills.delete(old.id); }
}

const handlers = {
  code({ code }) { setCode(code); },

  nearby({ devices }) { nearby = devices; renderNearby(); },

  sending(e) {
    const bill = makeBill(e.id, false, e);
    setState(bill, '相手に繋いでいます…', true);
    showRoute(bill);
    bill.els.actions.replaceChildren(cancelButton(bill, '取り消す'));
  },

  waiting({ id, peerName }) {
    const bill = bills.get(id);
    if (!bill) return;
    bill.peer = peerName;
    setMeta(bill);
    setState(bill, `${peerName} が受け取るのを待っています…`, true);
  },

  incoming(e) {
    const bill = makeBill(e.id, true, {
      firstName: e.files[0]?.name ?? 'ファイル', fileCount: e.fileCount, total: e.total, peerName: e.peerName,
    });
    bill.root.classList.add('asking');
    setState(bill, `${e.peerName} が送ろうとしています。受け取りますか？`);
    const list = h('ul', { class: 'bill-files' },
      ...e.files.map((f) => h('li', null, h('span', null, f.name), h('span', null, size(f.size)))),
      e.fileCount > e.files.length ? h('li', null, h('span', null, `ほか${e.fileCount - e.files.length}件`), h('span')) : null);
    bill.els.files = list;
    if (e.fileCount > 1) bill.els.actions.before(list);
    bill.els.actions.replaceChildren(
      h('button', { class: 'btn btn-blue', type: 'button', onclick: () => invoke('respond', { id: e.id, accept: true }) }, '受け取る'),
      h('button', { class: 'btn btn-line', type: 'button', onclick: () => invoke('respond', { id: e.id, accept: false }) }, '断る'),
    );
    bill.root.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
    document.title = `受け取りますか？ — ${e.peerName}`;
  },

  started({ id }) {
    const bill = bills.get(id);
    if (!bill) return;
    bill.root.classList.remove('asking');
    bill.els.files?.remove();
    setState(bill, bill.incoming ? '受け取っています' : '送っています');
    showRoute(bill);
    bill.els.actions.replaceChildren(cancelButton(bill, '中止する'));
    if (bill.incoming) document.title = 'Nifuda';
  },

  progress({ id, done, total, relayed }) {
    const bill = bills.get(id);
    if (!bill || bill.over) return;
    bill.root.style.setProperty('--p', total ? (done / total).toFixed(4) : '1');
    // 直近3秒ほどの平均で速さを出す（数字が暴れないように）
    const now = performance.now();
    const s = bill.samples;
    s.push([now, done]);
    while (s.length > 2 && now - s[0][0] > 3000) s.shift();
    const dt = (now - s[0][0]) / 1000;
    const speed = dt > 0.3 ? (done - s[0][1]) / dt : 0;
    bill.els.numsLeft.textContent = `${size(done)} / ${size(total)}`;
    const way = relayed == null ? '' : relayed ? '中継経由' : '直接';
    bill.els.numsRight.textContent = speed > 0
      ? [way, `${size(speed)}/秒`, eta((total - done) / speed)].filter(Boolean).join('・')
      : way;
  },

  done({ id, savedTo }) {
    const bill = bills.get(id);
    if (!bill) return;
    bill.root.style.setProperty('--p', '1');
    bill.els.numsRight.textContent = '';
    bill.els.numsLeft.textContent = size(bill.total);
    setState(bill, bill.incoming ? (saveLabel ? `保存しました（${saveLabel}）` : '保存しました') : '相手が保存しました');
    finish(bill, false, bill.incoming ? '受取済' : '配達済');
    bill.els.actions.replaceChildren(bill.incoming && !mobile
      ? h('button', { class: 'btn btn-line btn-sm', type: 'button', onclick: () => invoke('reveal', { path: savedTo }) }, '保存した場所を開く')
      : '');
  },

  failed({ id, reason, detail, kept }) {
    const bill = bills.get(id);
    if (!bill) return;
    if (bill.incoming) document.title = 'Nifuda';
    // 自分で断った申し込みは、記録に残すまでもない
    if (bill.incoming && reason === 'declined') {
      bill.root.remove();
      bills.delete(id);
      return;
    }
    bill.els.files?.remove();
    bill.els.nums.hidden = true;
    bill.els.route.hidden = true;
    const text = REASONS[reason] || '失敗しました。';
    const why = detail && (reason === 'io' || reason === 'nothingToSend' || reason === 'badCode') ? `（${detail}）` : '';
    const left = kept ? `先に届いた${kept}件は、保存先に残っています。` : '';
    setState(bill, text + why + left);
    finish(bill, true, reason === 'declined' ? '辞退' : '中止');
    bill.els.actions.replaceChildren(kept && !mobile
      ? h('button', { class: 'btn btn-line btn-sm', type: 'button', onclick: () => invoke('reveal', { path: null }) }, '保存先を開く')
      : '');
    if (!bill.incoming && reason === 'badCode') hint(text);
  },
};

// ───────── この端末 ─────────

let myCode = null;
let mobile = false;
/** スマートフォンで保存先を言葉で示す表示名 */
let saveLabel = null;

function setCode(code) {
  myCode = code;
  $('copyCode').disabled = !code;
  $('myCode').textContent = code
    ? `${code.slice(0, 14)}…${code.slice(-8)}`
    : 'インターネットに未接続（近くの端末とは送受信できます）';
  $('myCode').title = code || '';
}

async function copy(text) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const ta = h('textarea', { style: 'position:fixed;opacity:0' });
    ta.value = text;
    document.body.append(ta);
    ta.select();
    document.execCommand('copy');
    ta.remove();
  }
}

function wire() {
  $('pickFiles').onclick = () => pick('pick_files');
  $('pickFolders').onclick = () => pick('pick_folders');
  $('cargoAdd').onclick = () => pick('pick_files');
  $('cargoClear').onclick = () => { cargo = []; renderCargo(); };

  $('codeForm').onsubmit = (e) => {
    e.preventDefault();
    const code = $('codeIn').value.trim();
    if (!code) { hint('相手の共有コードを貼り付けてください。'); $('codeIn').focus(); return; }
    sendTo('code', code);
  };
  $('codeIn').onkeydown = (e) => {
    if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); $('codeForm').requestSubmit(); }
  };

  $('copyCode').onclick = async () => {
    if (!myCode) return;
    await copy(myCode);
    toast('共有コードをコピーしました。相手に送ってください。');
  };
  $('openDir').onclick = () => invoke('reveal', { path: null });
  $('changeDir').onclick = async () => {
    const dir = await invoke('choose_download_dir');
    if (dir) { $('saveDir').textContent = dir; $('saveDir').title = dir; }
  };
  $('clearLog').onclick = () => {
    for (const [id, bill] of bills) {
      if (bill.over) { bill.root.remove(); bills.delete(id); }
    }
    $('clearLog').hidden = true;
  };

  const dlg = $('nameDlg');
  $('me').onclick = () => { $('nameIn').value = $('meName').textContent; dlg.showModal(); $('nameIn').select(); };
  $('nameCancel').onclick = () => dlg.close();
  $('nameForm').onsubmit = async (e) => {
    e.preventDefault();
    const name = $('nameIn').value.trim();
    if (name) $('meName').textContent = await invoke('set_name', { name });
    dlg.close();
  };

  // 右クリックのメニュー（再読み込みなど）は、入力欄以外では出さない
  document.addEventListener('contextmenu', (e) => {
    if (!e.target.closest('textarea, input')) e.preventDefault();
  });
}

async function wireDrop() {
  const veil = $('dropVeil');
  const webview = window.__TAURI__.webview?.getCurrentWebview?.();
  if (!webview) return;
  await webview.onDragDropEvent(({ payload }) => {
    if (payload.type === 'enter' || payload.type === 'over') veil.hidden = false;
    else {
      veil.hidden = true;
      if (payload.type === 'drop' && payload.paths?.length) addPaths(payload.paths);
    }
  });
}

async function main() {
  wire();
  await listen('share', ({ payload }) => handlers[payload.type]?.(payload));
  // 転送の途中で窓を閉じようとしたときだけ、一度確かめる
  await listen('confirm-close', () => { if (!$('closeDlg').open) $('closeDlg').showModal(); });
  $('closeStay').onclick = () => $('closeDlg').close();
  $('closeQuit').onclick = () => invoke('quit');
  let state;
  try {
    state = await invoke('init');
  } catch (e) {
    $('fatal').hidden = false;
    $('fatal').textContent = `通信を始められませんでした。アプリを開き直してください。（${e}）`;
    return;
  }
  $('meName').textContent = state.name;
  $('saveDir').textContent = state.downloadDir;
  $('saveDir').title = state.downloadDir;
  setCode(state.code);
  nearby = state.nearby;
  renderNearby();
  mobile = state.mobile;
  saveLabel = state.saveLabel || null;
  if (saveLabel) { $('saveDir').textContent = saveLabel; $('saveDir').title = saveLabel; }
  if (state.mobile) {
    $('pickFolders').hidden = true;
    $('changeDir').hidden = true;
    $('openDir').hidden = true;
    $('drop').querySelector('.drop-lead').textContent = '送るファイルを選ぶ';
    $('foot').textContent = 'アプリを終了すると通信も止まります。常駐して裏で動き続ける仕組みは入れていません。';
  }
  await wireDrop();
}

main();
