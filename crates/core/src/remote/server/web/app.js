'use strict';

const $ = (id) => document.getElementById(id);
const CARDS = ['player', 'queue-card', 'search-card', 'lists-card'];

let ws = null;
let opened = false;
let state = null;
let receivedAt = 0;
let nextId = 1;
let pending = new Map();
let results = [];
let seekDragging = false;
let volumeTimer = 0;
let listsLoaded = false;
let lastQueueSeq = -1;

function toast(text) {
  const el = $('toast');
  el.textContent = text;
  el.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => { el.hidden = true; }, 3000);
}

function showLogin(message) {
  $('login').hidden = false;
  for (const id of CARDS) $(id).hidden = true;
  $('logout').hidden = true;
  $('login-error').textContent = message || '';
}

function showCards(on) {
  for (const id of CARDS) $(id).hidden = !on;
  $('login').hidden = true;
  $('logout').hidden = !on;
}

function connect() {
  const scheme = location.protocol === 'https:' ? 'wss:' : 'ws:';
  ws = new WebSocket(`${scheme}//${location.host}/ws`);
  ws.onopen = () => {
    opened = true;
    $('banner').hidden = true;
    showCards(true);
    send({ t: 'ping' });
  };
  ws.onmessage = (event) => {
    let msg;
    try { msg = JSON.parse(event.data); } catch (_) { return; }
    onMessage(msg);
  };
  ws.onclose = () => {
    if (!opened) {
      showLogin('Не удалось подключиться. Проверьте PIN или адрес сервера.');
      return;
    }
    showCards(false);
    $('banner').hidden = false;
    setTimeout(connect, 2000);
  };
  ws.onerror = () => {};
}

function send(message) {
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  message.id = nextId++;
  message.t = message.t || (message.cmd !== undefined ? 'cmd' : 'ping');
  ws.send(JSON.stringify(message));
}

function request(method, url, body) {
  return new Promise((resolve, reject) => {
    if (!ws || ws.readyState !== WebSocket.OPEN) return reject(new Error('нет соединения'));
    const id = nextId++;
    pending.set(id, { resolve, reject });
    ws.send(JSON.stringify({ t: 'req', id, method, url, headers: {}, body: body || null }));
    setTimeout(() => {
      if (pending.delete(id)) reject(new Error('сервер не ответил'));
    }, 20000);
  });
}

function onMessage(msg) {
  if (msg.t === 'state') {
    const first = !state;
    const next = msg.state;
    // Очередь приходит только при изменении: иначе оставляем прежнюю.
    if (next.queue_seq === lastQueueSeq) {
      next.upcoming = state ? state.upcoming : [];
    } else {
      lastQueueSeq = next.queue_seq;
    }
    state = next;
    receivedAt = performance.now();
    render();
    if (first && state.uid) loadLists();
    return;
  }
  if (msg.t === 'resp') {
    const item = pending.get(msg.id);
    if (!item) return;
    pending.delete(msg.id);
    const bytes = Uint8Array.from(atob(msg.body || ''), (c) => c.charCodeAt(0));
    const text = new TextDecoder().decode(bytes);
    let json = {};
    try { json = JSON.parse(text); } catch (_) {}
    item.resolve(json);
    return;
  }
  if (msg.t === 'ack') {
    if (!msg.ok && msg.err) toast(msg.err);
    return;
  }
  if (msg.t === 'err') toast(msg.msg || 'Ошибка');
}

function api(path) {
  return request('GET', 'https://api.music.yandex.net' + path).then((json) => json.result);
}

function pic(uri, size) {
  if (!uri) return '';
  uri = uri.replace(/^https?:\/\//, '');
  if (uri.includes('/get-yandex-misc/')) size = 400;
  else if (uri.includes('/get-yapic/')) size = 200;
  else if (uri.includes('/get-music-feed-promotion/')) size = size <= 400 ? 400 : 800;
  else {
    const sizes = [50, 100, 200, 300, 400, 600, 1000];
    size = sizes.find((s) => s >= size) || 1000;
  }
  return 'https://' + uri.replace('%%', `${size}x${size}`);
}

function fmt(sec) {
  sec = Math.max(0, Math.floor(sec || 0));
  return `${Math.floor(sec / 60)}:${String(sec % 60).padStart(2, '0')}`;
}

function render() {
  if (!state) return;
  $('server').textContent = state.server_name || 'Пульт';
  const track = state.track;
  if (track) {
    $('title').textContent = track.title || '—';
    $('artists').textContent = track.artists || '';
    $('album').textContent = track.album_title || '';
    const cover = pic(track.cover, 400);
    if (cover) $('cover').src = cover; else $('cover').removeAttribute('src');
  } else {
    $('title').textContent = 'Ничего не играет';
    $('artists').textContent = '';
    $('album').textContent = '';
  }
  $('play').textContent = state.playing ? '⏸' : '▶';
  $('like').classList.toggle('liked', !!state.liked);
  $('shuffle').classList.toggle('on', !!state.shuffle);
  $('repeat').classList.toggle('on', state.repeat !== 'Off');
  $('repeat').title = state.repeat === 'One' ? 'Повтор трека' : state.repeat === 'All' ? 'Повтор списка' : 'Без повтора';

  const duration = state.duration || 0;
  if (!seekDragging) {
    $('seek').max = String(Math.max(1, Math.floor(duration)));
    $('seek').value = String(Math.min(duration, state.position || 0));
    $('pos').textContent = fmt(state.position || 0);
  }
  $('dur').textContent = fmt(duration);
  $('volume').value = String(state.volume ?? 0.6);

  renderQueue();
}

function renderQueue() {
  const list = $('queue');
  list.textContent = '';
  const upcoming = state.upcoming || [];
  if (!upcoming.length) {
    const empty = document.createElement('li');
    empty.className = 'muted';
    empty.textContent = 'Очередь пуста';
    list.appendChild(empty);
    return;
  }
  upcoming.forEach((track, index) => {
    const li = document.createElement('li');
    const left = document.createElement('div');
    const title = document.createElement('div');
    title.textContent = `${index + 1}. ${track.title || '—'}`;
    if (track.id === state.trackid) li.classList.add('playing');
    const sub = document.createElement('div');
    sub.className = 'item-sub';
    sub.textContent = track.artists || '';
    left.appendChild(title);
    left.appendChild(sub);
    const dur = document.createElement('div');
    dur.className = 'item-num';
    dur.textContent = fmt((track.duration_ms || 0) / 1000);
    li.appendChild(left);
    li.appendChild(dur);
    li.onclick = () => send({ cmd: { Jump: index } });
    list.appendChild(li);
  });
}

function tick() {
  if (!state || !state.playing || seekDragging) return;
  const elapsed = (performance.now() - receivedAt) / 1000;
  const position = Math.min(state.duration || 0, (state.position || 0) + elapsed);
  $('seek').value = String(position);
  $('pos').textContent = fmt(position);
}
setInterval(tick, 250);

function doSearch() {
  const text = $('q').value.trim();
  if (!text) return;
  api(`/search?text=${encodeURIComponent(text)}&type=track&page=0&nocorrect=false`)
    .then((result) => {
      results = (result && result.tracks && result.tracks.results) || [];
      const list = $('results');
      list.textContent = '';
      if (!results.length) {
        const li = document.createElement('li');
        li.className = 'muted';
        li.textContent = 'Ничего не найдено';
        list.appendChild(li);
        return;
      }
      results.forEach((track, index) => {
        const li = document.createElement('li');
        const left = document.createElement('div');
        const title = document.createElement('div');
        title.textContent = track.title || '—';
        const sub = document.createElement('div');
        sub.className = 'item-sub';
        sub.textContent = (track.artists || []).map((a) => a.name).join(', ');
        left.appendChild(title);
        left.appendChild(sub);
        li.appendChild(left);
        li.onclick = () => {
          const ids = results.map((t) => String(t.id));
          send({ cmd: { PlayIds: { ids, title: 'Поиск', start: index } } });
        };
        list.appendChild(li);
      });
    })
    .catch((e) => toast(e.message));
}

function loadLists() {
  if (listsLoaded || !state.uid) return;
  listsLoaded = true;
  api(`/users/${encodeURIComponent(state.uid)}/playlists`)
    .then((playlists) => {
      const list = $('playlists');
      list.textContent = '';
      (playlists || []).forEach((playlist) => {
        const li = document.createElement('li');
        const left = document.createElement('div');
        const title = document.createElement('div');
        title.textContent = playlist.title || 'Плейлист';
        const sub = document.createElement('div');
        sub.className = 'item-sub';
        sub.textContent = `${(playlist.owner && playlist.owner.login) || ''} · ${playlist.trackCount || 0} треков`;
        left.appendChild(title);
        left.appendChild(sub);
        li.appendChild(left);
        li.onclick = () => {
          api(`/users/${encodeURIComponent(state.uid)}/playlists/${encodeURIComponent(playlist.kind)}`)
            .then((full) => {
              const tracks = (full && full.tracks) || [];
              if (!tracks.length) return;
              send({ cmd: { PlayIds: { ids: tracks.map((t) => String(t.id)), title: playlist.title || 'Плейлист', start: 0 } } });
            })
            .catch((e) => toast(e.message));
        };
        list.appendChild(li);
      });
    })
    .catch((e) => toast(e.message));
}

$('pair').onclick = async () => {
  const pin = $('pin').value.trim();
  if (pin.length !== 4) {
    $('login-error').textContent = 'PIN — четыре цифры';
    return;
  }
  let clientId = localStorage.getItem('yam_client');
  if (!clientId) {
    clientId = Math.random().toString(16).slice(2) + Date.now().toString(16);
    localStorage.setItem('yam_client', clientId);
  }
  try {
    const response = await fetch('/pair', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ pin, name: navigator.platform || 'Браузер', os: 'web', client_id: clientId }),
    });
    if (!response.ok) {
      const data = await response.json().catch(() => ({}));
      const reasons = {
        pairing_closed: 'Окно спаривания закрыто — откройте его на компьютере',
        bad_pin: 'Неверный PIN',
        locked: 'Слишком много попыток, подождите 5 минут',
      };
      $('login-error').textContent = reasons[data.error] || 'Не удалось подключиться';
      return;
    }
    location.reload();
  } catch (e) {
    $('login-error').textContent = e.message;
  }
};

$('logout').onclick = async () => {
  try { await fetch('/logout', { method: 'POST' }); } catch (_) {}
  location.reload();
};

$('play').onclick = () => send({ cmd: 'PlayPause' });
$('next').onclick = () => send({ cmd: 'Next' });
$('prev').onclick = () => send({ cmd: 'Prev' });
$('shuffle').onclick = () => send({ cmd: { Shuffle: !(state && state.shuffle) } });
$('repeat').onclick = () => {
  const order = ['Off', 'All', 'One'];
  const current = (state && state.repeat) || 'Off';
  const next = order[(order.indexOf(current) + 1) % order.length];
  send({ cmd: { Repeat: next } });
};
$('like').onclick = () => {
  if (!state || !state.track) return;
  send({ cmd: { LikeTrack: state.track } });
};
$('dislike').onclick = () => {
  if (!state || !state.track) return;
  send({ cmd: { DislikeTrack: state.track } });
};
$('wave').onclick = () => send({ cmd: { Wave: 'Wave' } });

$('seek').oninput = () => {
  seekDragging = true;
  $('pos').textContent = fmt(Number($('seek').value));
};
$('seek').onchange = () => {
  const value = Number($('seek').value);
  send({ cmd: { Seek: value }, trackid: state ? state.trackid : null });
  setTimeout(() => { seekDragging = false; }, 700);
};
$('volume').oninput = () => {
  const value = Number($('volume').value);
  clearTimeout(volumeTimer);
  volumeTimer = setTimeout(() => send({ cmd: { Volume: value } }), 100);
};

$('go').onclick = doSearch;
$('q').onkeydown = (event) => { if (event.key === 'Enter') doSearch(); };

connect();
setTimeout(() => { if (!opened) showLogin(''); }, 1500);
