const statusUrl = '/api/status';

function setText(id, value) {
  const element = document.getElementById(id);
  if (element) element.textContent = value;
}

async function refresh() {
  try {
    const response = await fetch(statusUrl, { cache: 'no-store' });
    if (!response.ok) throw new Error(`${response.status}`);
    const status = await response.json();
    setText('height', status.height ?? '—');
    setText('bits', status.bits ?? '—');
    setText('difficulty', Number(status.difficulty || 0).toFixed(2));
    setText('peers', status.peers ?? '—');
    setText('live-note', `Protocol ${status.protocol ?? 5} · ${status.supply_cap ?? '42,000,000 SVC'} cap · synced from node.savecoin.eu`);
  } catch (error) {
    setText('live-note', 'Live stats temporarily unavailable; the node may be restarting.');
  }
}

if (document.getElementById('live')) {
  refresh();
  setInterval(refresh, 15000);
}
