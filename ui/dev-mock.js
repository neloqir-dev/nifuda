// ブラウザで見た目を確かめるための見本。アプリの中では読み込まれない。
// 実際の通信はしない。

const listeners = [];
const emit = (payload) => listeners.forEach((fn) => fn({ payload }));
let nextId = 1;

function run(id, total, incoming) {
  let done = 0;
  emit({ type: 'started', id });
  const timer = setInterval(() => {
    done = Math.min(total, done + total / 40);
    emit({ type: 'progress', id, done: Math.round(done), total, relayed: !incoming });
    if (done >= total) {
      clearInterval(timer);
      emit({ type: 'done', id, savedTo: incoming ? '/Users/me/Downloads/見積書.pdf' : null });
    }
  }, 200);
  timers.set(id, timer);
}
const timers = new Map();

const commands = {
  init: () => ({
    id: 'me', name: '書斎のMac', mobile: false,
    code: 'endpointac3e33hsl7q4h7s4iftiqskypfhubt25nr5nasfdmvcv2atfh2f4iaiaenuhi5dqom5c6l3bobztcljrfzzgk3dbpexg4mbonfzg62bonruw42zof4',
    downloadDir: '/Users/me/Downloads',
    nearby: [{ id: 'a', name: '居間のWindows' }, { id: 'b', name: 'Pixel 9' }],
  }),
  pick_files: () => ['/Users/me/Documents/旅行の写真.zip', '/Users/me/Documents/議事録 2026-12.docx'],
  pick_folders: () => ['/Users/me/Documents/素材'],
  describe_paths: ({ paths }) => paths.map((path, i) => ({
    path, name: path.split('/').pop(), isDir: !path.includes('.'),
    files: path.includes('.') ? 1 : 128, size: [734003200, 48211, 91234567][i % 3],
  })),
  send: ({ kind, paths }) => {
    const id = nextId++;
    const total = 734051411;
    setTimeout(() => emit({ type: 'sending', id, peerName: kind === 'nearby' ? '居間のWindows' : null, fileCount: paths.length, total, firstName: paths[0].split('/').pop() }));
    setTimeout(() => emit({ type: 'waiting', id, peerName: '居間のWindows' }), 700);
    setTimeout(() => run(id, total, false), 2200);
    return id;
  },
  respond: ({ id, accept }) => {
    if (accept) run(id, 2411724, true);
    else emit({ type: 'failed', id, reason: 'declined', detail: null });
  },
  cancel: ({ id }) => {
    clearInterval(timers.get(id));
    emit({ type: 'failed', id, reason: 'cancelled', detail: null });
  },
  set_name: ({ name }) => name,
  choose_download_dir: () => '/Volumes/外付け/受け取り',
  reveal: () => null,
};

window.__TAURI__ = {
  core: { invoke: async (cmd, args) => commands[cmd](args || {}) },
  event: { listen: async (_name, fn) => { listeners.push(fn); } },
};

// 開いて少ししたら、受け取りの申し込みが1件届く
setTimeout(() => emit({
  type: 'incoming', id: 900, peerName: 'Pixel 9', peerId: 'b', fileCount: 3, total: 2411724,
  files: [{ name: '見積書.pdf', size: 311724 }, { name: 'IMG_2041.jpg', size: 1100000 }, { name: 'IMG_2042.jpg', size: 1000000 }],
}), 900);
if (location.hash === '#failed') {
  setTimeout(() => {
    emit({ type: 'sending', id: 800, peerName: null, fileCount: 1, total: 5000, firstName: 'メモ.txt' });
    emit({ type: 'failed', id: 800, reason: 'unreachable', detail: null });
  }, 300);
}
