const $ = (id) => document.getElementById(id);

function esc(value) {
  return String(value).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

function short(value, n = 18) {
  const s = String(value);
  return s.length > n * 2 ? `${s.slice(0, n)}…${s.slice(-n)}` : s;
}

function card(label, value) {
  return `<div class="card"><b>${esc(value)}</b><span>${esc(label)}</span></div>`;
}

async function api(path, options) {
  const response = await fetch(path, options);
  if (!response.ok) throw new Error(`${response.status} ${await response.text()}`);
  return response.json();
}

async function refresh() {
  try {
    const [status, peers, blocks, mempool] = await Promise.all([
      api('/api/status'), api('/api/peers'), api('/api/blocks'), api('/api/mempool'),
    ]);
    $('stats').innerHTML = [
      card('height', status.height), card('tip bits', status.bits),
      card('difficulty', Number(status.difficulty).toFixed(2)),
      card('peers', status.peers), card('mempool', status.mempool),
      card('pieces', status.pieces), card('protocol', status.protocol),
    ].join('');
    $('endpoint').textContent = status.endpoint || 'endpoint still starting…';
    $('peers').innerHTML = peers.length
      ? peers.map((p) => `<tr><td>${esc(p.endpoint)}</td><td>${p.height}</td><td>${esc(short(p.tip, 10))}</td><td>${new Date(p.last_seen * 1000).toLocaleTimeString()}</td></tr>`).join('')
      : '<tr><td colspan="4" class="empty">No peers yet — add one above and it will gossip your address to the rest of the swarm.</td></tr>';
    $('blocks').innerHTML = blocks.map((b) => `<tr><td>${b.index}</td><td>${esc(b.hash)}</td><td>${b.txs}</td><td>${new Date(b.timestamp * 1000).toLocaleString()}</td></tr>`).join('');
    $('mempool').innerHTML = mempool.length
      ? mempool.map((t) => `<tr><td>${esc(short(t.id, 12))}</td><td>${esc(short(t.from, 10))}</td><td>${esc(short(t.to, 10))}</td><td>${t.amount}</td><td>${t.fee}</td></tr>`).join('')
      : '<tr><td colspan="5" class="empty">Empty</td></tr>';
  } catch (error) {
    $('notice').textContent = `refresh failed: ${error.message}`;
  }
}

$('add-peer').addEventListener('click', async () => {
  const endpoint = $('peer-input').value.trim();
  $('notice').textContent = 'adding…';
  try {
    const token = $('rpc-token').value.trim();
    if (!token) throw new Error('enter the node rpc-token to add a peer');
    const result = await api('/api/peers', {
      method: 'POST', headers: {
        'Content-Type': 'application/json',
        Authorization: `Bearer ${token}`,
      }, body: JSON.stringify({ endpoint }),
    });
    $('notice').textContent = result.message;
    $('peer-input').value = '';
    refresh();
  } catch (error) {
    $('notice').textContent = `failed: ${error.message}`;
  }
});

refresh();
setInterval(refresh, 3000);
