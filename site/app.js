// The public node serves the read-only API with permissive CORS, so the site
// works both when reverse-proxied on the same origin and when hosted statically.
const API_BASE = 'https://node.savecoin.eu';
const statusUrl = `${API_BASE}/api/status`;
const activeNodesUrl = `${API_BASE}/api/nodes/active`;

function setText(id, value) {
  const element = document.getElementById(id);
  if (element) element.textContent = value;
}

function shortEndpoint(endpoint) {
  if (!endpoint) return '—';
  if (endpoint.endsWith('.onion:80') || endpoint.includes('.onion:')) {
    const name = endpoint.split('.onion')[0];
    return name.length > 18 ? `${name.slice(0, 10)}…${name.slice(-6)}.onion` : endpoint;
  }
  return endpoint;
}

function ageLabel(seconds, self) {
  if (self) return 'this node';
  if (seconds == null) return '—';
  if (seconds < 60) return `${seconds}s ago`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;
  return `${Math.floor(minutes / 60)}h ago`;
}

async function refreshStatus() {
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

async function refreshActiveNodes() {
  const body = document.getElementById('active-nodes-body');
  const count = document.getElementById('active-count');
  if (!body) return;
  try {
    const response = await fetch(activeNodesUrl, { cache: 'no-store' });
    if (!response.ok) throw new Error(`${response.status}`);
    const data = await response.json();
    const nodes = Array.isArray(data.nodes) ? data.nodes : [];
    if (count) count.textContent = `${nodes.length} / ${data.network_height ?? '—'}`;
    if (nodes.length === 0) {
      body.innerHTML = '<tr><td colspan="5">No fully synced active nodes in the last 5 minutes yet.</td></tr>';
      return;
    }
    body.replaceChildren();
    for (const node of nodes) {
      const row = document.createElement('tr');

      const endpointCell = document.createElement('td');
      endpointCell.className = 'node-endpoint';
      const code = document.createElement('code');
      code.textContent = shortEndpoint(node.endpoint);
      code.title = node.endpoint || '';
      endpointCell.appendChild(code);

      const networkCell = document.createElement('td');
      networkCell.textContent = node.network === 'onion' ? '🧅 onion' : '🌐 clearnet';

      const heightCell = document.createElement('td');
      heightCell.textContent = node.height ?? '—';

      const seenCell = document.createElement('td');
      seenCell.textContent = ageLabel(node.last_seen_seconds_ago, node.self);

      const roleCell = document.createElement('td');
      if (node.self) {
        const badge = document.createElement('span');
        badge.className = 'node-badge';
        badge.textContent = 'bootstrap';
        roleCell.appendChild(badge);
      } else {
        roleCell.textContent = 'peer';
      }

      row.append(endpointCell, networkCell, heightCell, seenCell, roleCell);
      body.appendChild(row);
    }
  } catch (error) {
    if (count) count.textContent = 'offline';
    body.innerHTML = '<tr><td colspan="5">Active-node directory is unavailable while the bootstrap node restarts.</td></tr>';
  }
}

if (document.getElementById('live')) {
  refreshStatus();
  refreshActiveNodes();
  setInterval(refreshStatus, 15000);
  setInterval(refreshActiveNodes, 15000);
}

// Donation address copy buttons (works without a JS framework).
document.addEventListener('click', async (event) => {
  const button = event.target.closest('.copy-button');
  if (!button) return;
  const target = document.getElementById(button.dataset.copy);
  const value = target ? target.textContent.trim() : '';
  if (!value) return;
  const original = button.textContent;
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(value);
    } else {
      const range = document.createRange();
      range.selectNodeContents(target);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      document.execCommand('copy');
      selection.removeAllRanges();
    }
    button.textContent = 'Copied ✓';
    button.classList.add('copied');
  } catch (error) {
    button.textContent = 'Select & copy manually';
  }
  setTimeout(() => {
    button.textContent = original;
    button.classList.remove('copied');
  }, 2200);
});
