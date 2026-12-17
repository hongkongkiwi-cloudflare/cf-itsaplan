const state = {
  me: null,
  projects: [],
  teams: [],
  current: null,
  columns: [],
  issues: [],
  selectedIssue: null,
  rev: null,
  pollTimer: null,
  tab: 'board',
};

const $ = (id) => document.getElementById(id);

function esc(value) {
  return String(value ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function toast(message) {
  const el = $('toast');
  el.textContent = message;
  el.classList.remove('hidden');
  clearTimeout(toast._timer);
  toast._timer = setTimeout(() => el.classList.add('hidden'), 3000);
}

async function api(path, options = {}) {
  const init = {
    method: options.method || 'GET',
    credentials: 'include',
    headers: { ...(options.headers || {}) },
  };
  if (options.json !== undefined) {
    init.headers['content-type'] = 'application/json';
    init.body = JSON.stringify(options.json);
  } else if (options.body !== undefined) {
    init.body = options.body;
  }
  const res = await fetch(path, init);
  let data = null;
  const type = res.headers.get('content-type') || '';
  if (res.status !== 204 && type.includes('application/json')) {
    data = await res.json().catch(() => null);
  }
  if (!res.ok) {
    const message = (data && data.error) || `Request failed (${res.status})`;
    const err = new Error(message);
    err.status = res.status;
    err.data = data;
    throw err;
  }
  return data;
}

// --- Auth ------------------------------------------------------------------

function showAuth() {
  $('app-view').classList.add('hidden');
  $('auth-view').classList.remove('hidden');
  stopPolling();
}

function showApp() {
  $('auth-view').classList.add('hidden');
  $('app-view').classList.remove('hidden');
  $('user-label').textContent = state.me ? `${state.me.name} (${state.me.email})` : '';
}

function setAuthTab(tab) {
  const signin = tab === 'signin';
  $('tab-signin').classList.toggle('active', signin);
  $('tab-signup').classList.toggle('active', !signin);
  $('signin-form').classList.toggle('hidden', !signin);
  $('signup-form').classList.toggle('hidden', signin);
  $('auth-error').classList.add('hidden');
}

function authError(error) {
  const el = $('auth-error');
  el.textContent = error.message || 'Something went wrong';
  el.classList.remove('hidden');
}

$('tab-signin').addEventListener('click', () => setAuthTab('signin'));
$('tab-signup').addEventListener('click', () => setAuthTab('signup'));

$('signin-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const form = new FormData(event.target);
  try {
    const data = await api('/api/auth/sign-in/email', {
      method: 'POST',
      json: { email: String(form.get('email') || ''), password: String(form.get('password') || '') },
    });
    state.me = data.user;
    await boot();
  } catch (error) {
    authError(error);
  }
});

$('signup-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const form = new FormData(event.target);
  try {
    const data = await api('/api/auth/sign-up/email', {
      method: 'POST',
      json: {
        name: String(form.get('name') || ''),
        email: String(form.get('email') || ''),
        password: String(form.get('password') || ''),
      },
    });
    state.me = data.user;
    await boot();
  } catch (error) {
    authError(error);
  }
});

$('signout-btn').addEventListener('click', async () => {
  try {
    await api('/api/auth/sign-out', { method: 'POST' });
  } catch (_) {
    // Ignore errors while signing out.
  }
  state.me = null;
  state.current = null;
  state.selectedIssue = null;
  $('drawer').classList.add('hidden');
  showAuth();
});

// --- Boot and data ---------------------------------------------------------

async function boot() {
  try {
    state.me = await api('/me');
  } catch (error) {
    if (error.status === 401) {
      showAuth();
      return;
    }
    toast(error.message);
    showAuth();
    return;
  }
  showApp();
  await loadProjects();
}

async function loadProjects() {
  const [projects, teams] = await Promise.all([api('/projects'), api('/teams')]);
  state.projects = projects || [];
  state.teams = teams || [];
  renderSidebar();
}

function renderSidebar() {
  const list = $('project-list');
  if (!state.projects.length) {
    list.innerHTML = '<p class="muted" style="padding:4px 8px;margin:0">No projects yet.</p>';
  } else {
    list.innerHTML = state.projects
      .map(
        (project) => `
        <button class="project-item ${state.current && state.current.project.id === project.id ? 'active' : ''}" data-path="${esc(project.pathKey)}" type="button">
          <span>${esc(project.name)}</span>
          <span class="key">${esc(project.key)}</span>
        </button>`,
      )
      .join('');
  }
  list.querySelectorAll('button[data-path]').forEach((button) => {
    button.addEventListener('click', () => openProject(button.dataset.path));
  });

  const teamSelect = $('team-select');
  teamSelect.innerHTML = state.teams
    .map((team) => `<option value="${team.id}">${esc(team.workspaceName)} / ${esc(team.name)}</option>`)
    .join('');
}

$('project-form').addEventListener('submit', async (event) => {
  event.preventDefault();
  const form = new FormData(event.target);
  const teamId = Number(form.get('teamId'));
  if (!teamId) {
    toast('Create a team in a workspace first');
    return;
  }
  try {
    const created = await api(`/teams/${teamId}/projects`, {
      method: 'POST',
      json: {
        name: String(form.get('name') || ''),
        key: String(form.get('key') || ''),
        description: '',
      },
    });
    event.target.reset();
    await loadProjects();
    await openProject(created.pathKey);
  } catch (error) {
    toast(error.message);
  }
});

async function openProject(pathKey) {
  try {
    const scaffold = await api(`/projects/${encodeURIComponent(pathKey)}`);
    state.current = scaffold;
    state.columns = (scaffold.columns || []).slice().sort((a, b) => a.position - b.position);
    $('project-title').textContent = scaffold.project.name;
    $('project-key').textContent = `${scaffold.project.pathKey} · ${scaffold.project.myAccess.owner ? 'owner' : scaffold.project.myAccess.readOnly ? 'read-only' : 'member'}`;
    renderSidebar();
    setTab('board');
    startPolling();
  } catch (error) {
    toast(error.message);
  }
}

async function loadBoard(resetRev) {
  if (!state.current) return;
  const pathKey = state.current.project.pathKey;
  state.issues = await api(`/projects/${encodeURIComponent(pathKey)}/issues/board`);
  renderBoard();
  if (resetRev) {
    state.rev = null;
    await checkRev();
  }
}

function renderBoard() {
  const board = $('board');
  if (!state.current) {
    board.innerHTML = '<p class="muted empty">Create a project or pick one in the sidebar.</p>';
    return;
  }
  board.innerHTML = state.columns
    .map((column) => {
      const issues = state.issues
        .filter((issue) => issue.columnId === column.id)
        .sort((a, b) => a.position - b.position);
      return `
        <section class="column" data-column="${column.id}">
          <div class="column-head">
            <div class="column-title">
              <span class="dot ${esc(column.stateType)}"></span>
              <span>${esc(column.name)}</span>
              <span class="count">${issues.length}</span>
            </div>
            <button class="add-btn" data-add="${column.id}" title="New issue" type="button">+</button>
          </div>
          <div class="cards">
            ${issues.map(renderCard).join('')}
          </div>
        </section>`;
    })
    .join('');

  board.querySelectorAll('.card').forEach((card) => {
    card.addEventListener('click', () => openIssue(Number(card.dataset.id)));
  });
  board.querySelectorAll('button[data-add]').forEach((button) => {
    button.addEventListener('click', () => createIssue(Number(button.dataset.add)));
  });
}

function renderCard(issue) {
  const priority = issue.priority && issue.priority !== 'none'
    ? `<span class="pill ${esc(issue.priority)}">${esc(issue.priority)}</span>`
    : '';
  return `
    <article class="card" data-id="${issue.id}">
      <div class="card-top">
        <span class="issue-id">${esc(issue.identifier)}</span>
        ${priority}
      </div>
      <div class="card-title">${esc(issue.title)}</div>
    </article>`;
}

async function createIssue(columnId) {
  const title = window.prompt('Issue title');
  if (!title || !title.trim()) return;
  try {
    const pathKey = state.current.project.pathKey;
    await api(`/projects/${encodeURIComponent(pathKey)}/issues`, {
      method: 'POST',
      json: { title: title.trim(), columnId },
    });
    await loadBoard(true);
  } catch (error) {
    toast(error.message);
  }
}

$('refresh-btn').addEventListener('click', () => {
  if (state.tab === 'board') loadBoard(true);
  else loadTab(state.tab);
});

// --- Secondary panels ------------------------------------------------------

document.querySelectorAll('#main-tabs button[data-tab]').forEach((button) => {
  button.addEventListener('click', () => setTab(button.dataset.tab));
});

function setTab(tab) {
  state.tab = tab;
  document.querySelectorAll('#main-tabs button[data-tab]').forEach((button) => {
    button.classList.toggle('active', button.dataset.tab === tab);
  });
  $('board').classList.toggle('hidden', tab !== 'board');
  $('panel').classList.toggle('hidden', tab === 'board');
  if (tab === 'board') loadBoard(true);
  else loadTab(tab);
}

async function loadTab(tab) {
  if (!state.current) {
    $('panel').innerHTML = '<p class="muted">Select a project first.</p>';
    return;
  }
  try {
    if (tab === 'documents') await renderDocuments();
    else if (tab === 'notes') await renderNotes();
    else if (tab === 'analytics') await renderAnalytics();
    else if (tab === 'notifications') await renderNotifications();
    else if (tab === 'settings') await renderSettings();
  } catch (error) {
    $('panel').innerHTML = `<p class="error">${esc(error.message)}</p>`;
  }
}

async function renderDocuments() {
  const pathKey = encodeURIComponent(state.current.project.pathKey);
  const docs = (await api(`/projects/${pathKey}/documents`)) || [];
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Documents</h3>
      <form id="doc-form" class="row">
        <input name="title" placeholder="New document title" required maxlength="200" />
        <button type="submit">Create</button>
      </form>
      <div id="doc-list" class="stack compact">
        ${docs.length ? docs.map((d) => `<button class="project-item" data-doc="${d.id}" type="button"><span>${esc(d.title)}</span><span class="key">${esc(formatDate(d.updatedAt))}</span></button>`).join('') : '<p class="muted">No documents yet.</p>'}
      </div>
      <div id="doc-editor" class="stack hidden"></div>
    </div>`;
  $('doc-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/documents`, { method: 'POST', json: { title: String(form.get('title') || '') } });
      await renderDocuments();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-doc]').forEach((button) => {
    button.addEventListener('click', () => openDocument(Number(button.dataset.doc)));
  });
}

async function openDocument(id) {
  const doc = await api(`/documents/${id}`);
  const editor = $('doc-editor');
  editor.classList.remove('hidden');
  editor.innerHTML = `
    <label>Title <input id="doc-title" value="${esc(doc.title)}" maxlength="200" /></label>
    <label>Content <textarea id="doc-content" rows="12">${esc(doc.content || '')}</textarea></label>
    <div class="row">
      <button id="doc-save" class="primary" type="button">Save</button>
      <button id="doc-delete" class="danger" type="button">Delete</button>
    </div>`;
  $('doc-save').addEventListener('click', async () => {
    try {
      await api(`/documents/${id}`, { method: 'PATCH', json: { title: $('doc-title').value, content: $('doc-content').value } });
      toast('Document saved');
      await renderDocuments();
    } catch (error) { toast(error.message); }
  });
  $('doc-delete').addEventListener('click', async () => {
    if (!window.confirm(`Delete ${doc.title}?`)) return;
    try {
      await api(`/documents/${id}`, { method: 'DELETE' });
      await renderDocuments();
    } catch (error) { toast(error.message); }
  });
}

async function renderNotes() {
  const pathKey = encodeURIComponent(state.current.project.pathKey);
  const boards = (await api(`/projects/${pathKey}/note-boards`)) || [];
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Note boards</h3>
      <form id="note-form" class="stack compact">
        <input name="title" placeholder="Board title" required maxlength="200" />
        <input name="description" placeholder="Description" maxlength="4000" />
        <button type="submit">Create board</button>
      </form>
      <div class="stack compact">
        ${boards.length ? boards.map((b) => `<div class="comment"><strong>${esc(b.title)}</strong><p class="muted">${esc(b.description || 'No description')} · ${(b.notes || []).length} notes</p></div>`).join('') : '<p class="muted">No note boards yet.</p>'}
      </div>
    </div>`;
  $('note-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/note-boards`, { method: 'POST', json: { title: String(form.get('title') || ''), description: String(form.get('description') || '') } });
      await renderNotes();
    } catch (error) { toast(error.message); }
  });
}

function chartSvg(series) {
  const width = 340;
  const height = 150;
  const pad = 18;
  const maxValue = Math.max(1, ...series.flatMap((s) => s.values));
  const count = Math.max(1, ...series.map((s) => s.values.length));
  const x = (index) => (count === 1 ? width / 2 : pad + (index * (width - pad * 2)) / (count - 1));
  const y = (value) => height - pad - (value / maxValue) * (height - pad * 2);
  const lines = series
    .map((s) => {
      const points = s.values.map((value, index) => `${x(index).toFixed(1)},${y(value).toFixed(1)}`).join(' ');
      return `<polyline fill="none" stroke="${esc(s.color)}" stroke-width="2" points="${points}" />`;
    })
    .join('');
  const dots = series
    .flatMap((s) => s.values.map((value, index) => `<circle cx="${x(index).toFixed(1)}" cy="${y(value).toFixed(1)}" r="2" fill="${esc(s.color)}" />`))
    .join('');
  const grid = [0, 0.5, 1]
    .map((f) => `<line x1="${pad}" x2="${width - pad}" y1="${y(maxValue * f).toFixed(1)}" y2="${y(maxValue * f).toFixed(1)}" stroke="currentColor" stroke-opacity="0.12" />`)
    .join('');
  const legend = series
    .map((s) => `<span class="legend-item"><i style="background:${esc(s.color)}"></i>${esc(s.name)}</span>`)
    .join('');
  return `<div class="chart">
    <svg viewBox="0 0 ${width} ${height}" role="img" aria-label="${esc(series.map((s) => s.name).join(', '))} chart">
      ${grid}${lines}${dots}
      <text x="${pad}" y="${height - 4}" font-size="9" fill="currentColor" opacity="0.6">0</text>
      <text x="${width - pad}" y="${height - 4}" font-size="9" text-anchor="end" fill="currentColor" opacity="0.6">${maxValue}</text>
    </svg>
    <div class="chart-legend">${legend}</div>
  </div>`;
}

function barsHtml(list) {
  const items = list || [];
  const max = Math.max(1, ...items.map((r) => r.count || 0));
  if (!items.length) return '<p class="muted">None</p>';
  return items
    .map(
      (r) =>
        `<div class="bar-row"><span class="bar-label">${esc(r.name)}</span><span class="bar-track"><span class="bar-fill" style="width:${Math.round(((r.count || 0) / max) * 100)}%"></span></span><span class="bar-count">${r.count}</span></div>`
    )
    .join('');
}

async function renderAnalytics() {
  const pathKey = encodeURIComponent(state.current.project.pathKey);
  const [stats, breakdown, pulse, throughput, burnup] = await Promise.all([
    api(`/projects/${pathKey}/analytics/stats`),
    api(`/projects/${pathKey}/analytics/breakdown`),
    api(`/projects/${pathKey}/analytics/pulse?days=14`),
    api(`/projects/${pathKey}/analytics/throughput?days=14`),
    api(`/projects/${pathKey}/analytics/burnup?days=14`),
  ]);
  const pulseDays = (pulse || []).map((p) => p.day);
  const burnupDays = (burnup || []).map((p) => p.day);
  const freshChart = pulseDays.length
    ? chartSvg([
        { name: 'Created', color: '#6366f1', values: pulse.map((p) => p.created) },
        { name: 'Completed', color: '#10b981', values: pulse.map((p) => p.completed) },
      ])
    : '<p class="muted">No data</p>';
  const throughputChart = (throughput || []).length
    ? chartSvg([{ name: 'Completed', color: '#10b981', values: throughput.map((p) => p.completed) }])
    : '<p class="muted">No data</p>';
  const burnupChart = burnupDays.length
    ? chartSvg([
        { name: 'Created', color: '#6366f1', values: burnup.map((p) => p.created) },
        { name: 'Completed', color: '#10b981', values: burnup.map((p) => p.completed) },
      ])
    : '<p class="muted">No data</p>';
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Analytics</h3>
      <div class="grid-2">
        <div class="comment"><strong>Totals</strong><p>Total ${stats.total} · Open ${stats.open} · Completed ${stats.completed} · Canceled ${stats.canceled} · Archived ${stats.archived}</p></div>
        <div class="comment"><strong>Pulse (last 14 days)</strong>${freshChart}</div>
      </div>
      <div class="grid-2">
        <div class="comment"><strong>Throughput (last 14 days)</strong>${throughputChart}</div>
        <div class="comment"><strong>Burnup (last 14 days)</strong>${burnupChart}</div>
      </div>
      <div class="grid-2">
        <div class="comment"><strong>By column</strong>${barsHtml(breakdown.byColumn)}</div>
        <div class="comment"><strong>By priority</strong>${barsHtml(breakdown.byPriority)}</div>
        <div class="comment"><strong>By type</strong>${barsHtml(breakdown.byType)}</div>
        <div class="comment"><strong>By assignee</strong>${barsHtml(breakdown.byAssignee)}</div>
      </div>
    </div>`;
}

async function renderNotifications() {
  const list = (await api('/notifications')) || [];
  $('panel').innerHTML = `
    <div class="stack">
      <div class="row">
        <h3>Notifications</h3>
        <button id="notif-read-all" type="button">Mark all read</button>
      </div>
      <div class="stack compact">
        ${list.length ? list.map((n) => `<div class="comment ${n.read ? '' : 'unread'}"><div class="comment-meta">${esc(n.kind)} · ${esc(formatDate(n.createdAt))}</div><strong>${esc(n.title)}</strong><p>${esc(n.body || '')}</p></div>`).join('') : '<p class="muted">No notifications.</p>'}
      </div>
    </div>`;
  $('notif-read-all').addEventListener('click', async () => {
    try {
      await api('/notifications/read-all', { method: 'POST' });
      await renderNotifications();
    } catch (error) { toast(error.message); }
  });
}

// --- Settings --------------------------------------------------------------

async function renderSettings() {
  const project = state.current.project;
  const pathKey = encodeURIComponent(project.pathKey);
  const teamId = project.teamId;
  const [fields, templates, webhooks, archive, integrations, agents, schedules] = await Promise.all([
    api(`/projects/${pathKey}/custom-fields`),
    api(`/projects/${pathKey}/issue-templates`),
    api(`/projects/${pathKey}/webhooks`),
    api(`/projects/${pathKey}/settings/auto-archive`),
    api(`/teams/${teamId}/integrations`).catch(() => []),
    api(`/projects/${pathKey}/ai-agents/options`).catch(() => []),
    api(`/projects/${pathKey}/agent-schedules`).catch(() => []),
  ]);
  const list = (items, row, empty) =>
    (items || []).length ? items.map(row).join('') : `<p class="muted">${empty}</p>`;
  const fieldTypes = ['text', 'markdown', 'url', 'number', 'boolean', 'date', 'select', 'multi_select', 'member'];
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Settings</h3>
      <div class="grid-2">
        <div class="stack">
          <strong>Custom fields</strong>
          <form id="field-form" class="stack compact">
            <input name="name" placeholder="Field name" required maxlength="120" />
            <select name="fieldType">${fieldTypes.map((t) => `<option value="${t}">${t}</option>`).join('')}</select>
            <button type="submit">Add field</button>
          </form>
          <div class="stack compact">${list(fields, (f) => `<div class="row spread"><span>${esc(f.name)} <span class="muted">${esc(f.fieldType)}</span></span><button data-del-field="${f.id}" class="danger" type="button">Delete</button></div>`, 'No custom fields.')}</div>
        </div>
        <div class="stack">
          <strong>Issue templates</strong>
          <form id="template-form" class="stack compact">
            <input name="name" placeholder="Template name" required maxlength="120" />
            <input name="description" placeholder="Description" maxlength="2000" />
            <button type="submit">Add template</button>
          </form>
          <div class="stack compact">${list(templates, (t) => `<div class="row spread"><span>${esc(t.name)}</span><button data-del-template="${t.id}" class="danger" type="button">Delete</button></div>`, 'No templates.')}</div>
        </div>
        <div class="stack">
          <strong>Webhooks</strong>
          <form id="webhook-form" class="stack compact">
            <input name="url" placeholder="https://example.com/hook" required maxlength="500" />
            <input name="events" placeholder="issue.created, issue.updated, comment.created" />
            <button type="submit">Add webhook</button>
          </form>
          <div class="stack compact">${list(webhooks, (w) => `<div class="row spread"><span>${esc(w.url)} <span class="muted">${esc((w.events || []).join(', '))}</span></span><button data-del-webhook="${w.id}" class="danger" type="button">Delete</button></div>`, 'No webhooks.')}</div>
        </div>
        <div class="stack">
          <strong>Auto-archive</strong>
          <form id="archive-form" class="stack compact">
            <label>Completed after (days) <input name="completedDays" type="number" min="1" max="3650" value="${archive.completedDays ?? ''}" /></label>
            <label>Canceled after (days) <input name="canceledDays" type="number" min="1" max="3650" value="${archive.canceledDays ?? ''}" /></label>
            <button type="submit">Save auto-archive</button>
          </form>
          <p class="muted">Leave a field empty to turn auto-archive off for that state.</p>
        </div>
        <div class="stack">
          <strong>Integrations</strong>
          <form id="integration-form" class="stack compact">
            <select name="provider">${['slack', 'discord', 'telegram', 'webhook'].map((p) => `<option value="${p}">${p}</option>`).join('')}</select>
            <input name="config" placeholder='{"webhookUrl":"https://..."}' required />
            <button type="submit">Add integration</button>
          </form>
          <div class="stack compact">${list(integrations, (i) => `<div class="row spread"><span>${esc(i.provider)} <span class="muted">${esc(i.name)}</span></span><button data-del-integration="${i.id}" class="danger" type="button">Delete</button></div>`, 'No integrations.')}</div>
        </div>
        <div class="stack">
          <strong>Agent schedules</strong>
          <form id="schedule-form" class="stack compact">
            <select name="agentId" required>${(agents || []).map((a) => `<option value="${a.id}">${esc(a.name)}</option>`).join('')}</select>
            <input name="name" placeholder="Schedule name" required maxlength="120" />
            <input name="prompt" placeholder="Prompt" maxlength="10000" />
            <input name="cron" placeholder="Cron (0 9 * * 1)" value="0 9 * * 1" />
            <button type="submit">Add schedule</button>
          </form>
          <div class="stack compact">${list(schedules, (s) => `<div class="row spread"><span>${esc(s.name)} <span class="muted">${esc(s.cron)} · next ${esc(formatDate(s.nextRunAt))}</span></span><button data-del-schedule="${s.id}" class="danger" type="button">Delete</button></div>`, agents && agents.length ? 'No schedules.' : 'No agents in this team.')}</div>
        </div>
      </div>
      <div class="stack">
        <strong>MCP and SCIM</strong>
        <p class="muted">MCP endpoint: <code>/mcp</code> with an account API key or the OAuth flow at <code>/.well-known/oauth-protected-resource</code>. SCIM 2.0 is served under <code>/scim/v2</code> with the <code>SCIM_TOKEN</code> bearer token.</p>
      </div>
    </div>`;

  const refresh = () => renderSettings().catch((error) => toast(error.message));
  $('field-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/custom-fields`, { method: 'POST', json: { name: String(form.get('name') || ''), fieldType: String(form.get('fieldType') || 'text') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('template-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/issue-templates`, { method: 'POST', json: { name: String(form.get('name') || ''), description: String(form.get('description') || '') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('webhook-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    const events = String(form.get('events') || '').split(',').map((e) => e.trim()).filter(Boolean);
    try {
      await api(`/projects/${pathKey}/webhooks`, { method: 'POST', json: { url: String(form.get('url') || ''), ...(events.length ? { events } : {}) } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('archive-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    const num = (v) => (String(v || '').trim() ? Number(v) : null);
    try {
      await api(`/projects/${pathKey}/settings/auto-archive`, { method: 'PATCH', json: { completedDays: num(form.get('completedDays')), canceledDays: num(form.get('canceledDays')) } });
      toast('Auto-archive saved');
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('integration-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    let config;
    try {
      config = JSON.parse(String(form.get('config') || '{}'));
    } catch (_) {
      toast('Integration config must be JSON');
      return;
    }
    try {
      await api(`/teams/${teamId}/integrations`, { method: 'POST', json: { provider: String(form.get('provider') || 'webhook'), config } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('schedule-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    const agentId = Number(form.get('agentId'));
    if (!agentId) { toast('Create an agent in the team first'); return; }
    try {
      await api(`/projects/${pathKey}/agent-schedules`, { method: 'POST', json: { agentId, name: String(form.get('name') || ''), prompt: String(form.get('prompt') || ''), cron: String(form.get('cron') || '0 9 * * 1') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-del-field]').forEach((b) => b.addEventListener('click', () => removeSetting(`/projects/${pathKey}/custom-fields/${b.dataset.delField}`, refresh)));
  $('panel').querySelectorAll('button[data-del-template]').forEach((b) => b.addEventListener('click', () => removeSetting(`/projects/${pathKey}/issue-templates/${b.dataset.delTemplate}`, refresh)));
  $('panel').querySelectorAll('button[data-del-webhook]').forEach((b) => b.addEventListener('click', () => removeSetting(`/webhooks/${b.dataset.delWebhook}`, refresh)));
  $('panel').querySelectorAll('button[data-del-integration]').forEach((b) => b.addEventListener('click', () => removeSetting(`/teams/${teamId}/integrations/${b.dataset.delIntegration}`, refresh)));
  $('panel').querySelectorAll('button[data-del-schedule]').forEach((b) => b.addEventListener('click', () => removeSetting(`/projects/${pathKey}/agent-schedules/${b.dataset.delSchedule}`, refresh)));
}

async function removeSetting(path, refresh) {
  if (!window.confirm('Delete this item?')) return;
  try {
    await api(path, { method: 'DELETE' });
    await refresh();
  } catch (error) { toast(error.message); }
}

// --- Issue drawer ----------------------------------------------------------

async function openIssue(issueId) {
  try {
    state.selectedIssue = await api(`/issues/${issueId}`);
    renderDrawer();
    $('drawer').classList.remove('hidden');
  } catch (error) {
    toast(error.message);
  }
}

$('drawer-close').addEventListener('click', () => {
  $('drawer').classList.add('hidden');
  state.selectedIssue = null;
});

function renderDrawer() {
  const issue = state.selectedIssue;
  if (!issue) return;
  $('drawer-id').textContent = issue.identifier;
  const columnOptions = state.columns
    .map(
      (column) =>
        `<option value="${column.id}" ${column.id === issue.columnId ? 'selected' : ''}>${esc(column.name)}</option>`,
    )
    .join('');
  const priorities = ['none', 'low', 'medium', 'high', 'urgent'];
  const priorityOptions = priorities
    .map((p) => `<option value="${p}" ${(issue.priority || 'none') === p ? 'selected' : ''}>${p}</option>`)
    .join('');
  const comments = (issue.comments || [])
    .map(
      (comment) => `
      <div class="comment">
        <div class="comment-meta">${esc(comment.authorName || comment.authorUserId || 'Member')} · ${esc(formatDate(comment.createdAt))}</div>
        <p>${esc(comment.body)}</p>
      </div>`,
    )
    .join('');
  const activity = (issue.activity || [])
    .map(
      (item) => `<div class="activity-item">${esc(formatDate(item.createdAt))} · ${esc(item.actorName || 'Someone')} ${esc(item.action)}${item.subject ? ` ${esc(item.subject)}` : ''}</div>`,
    )
    .join('');

  $('drawer-body').innerHTML = `
    <div class="stack">
      <label>Title <input id="issue-title" value="${esc(issue.title)}" maxlength="500" /></label>
      <label>Description <textarea id="issue-description">${esc(issue.description)}</textarea></label>
      <div class="grid-2">
        <label>Column <select id="issue-column">${columnOptions}</select></label>
        <label>Priority <select id="issue-priority">${priorityOptions}</select></label>
      </div>
      <div class="row">
        <button id="issue-save" class="primary" type="button">Save changes</button>
        <button id="issue-archive" type="button">Archive</button>
        <button id="issue-delete" class="danger" type="button">Delete</button>
      </div>
    </div>
    <div class="stack">
      <h3>Comments</h3>
      <div class="stack compact" id="comment-list">${comments || '<p class="muted" style="margin:0">No comments yet.</p>'}</div>
      <label>New comment <textarea id="comment-body" placeholder="Write a comment"></textarea></label>
      <button id="comment-submit" type="button">Add comment</button>
    </div>
    <div class="stack">
      <h3>Activity</h3>
      ${activity || '<p class="muted" style="margin:0">No activity yet.</p>'}
    </div>`;

  $('issue-save').addEventListener('click', saveIssue);
  $('issue-archive').addEventListener('click', archiveIssue);
  $('issue-delete').addEventListener('click', deleteIssue);
  $('comment-submit').addEventListener('click', addComment);
}

function formatDate(value) {
  if (!value) return '';
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return value;
  return date.toLocaleString();
}

async function saveIssue() {
  const issue = state.selectedIssue;
  if (!issue) return;
  const payload = {
    title: $('issue-title').value,
    description: $('issue-description').value,
    columnId: Number($('issue-column').value),
    priority: $('issue-priority').value,
  };
  try {
    state.selectedIssue = await api(`/issues/${issue.id}`, { method: 'PATCH', json: payload });
    toast('Issue saved');
    await loadBoard(true);
    await openIssue(issue.id);
  } catch (error) {
    toast(error.message);
  }
}

async function archiveIssue() {
  const issue = state.selectedIssue;
  if (!issue) return;
  try {
    await api(`/issues/${issue.id}/archive`, { method: 'POST' });
    toast('Issue archived');
    $('drawer').classList.add('hidden');
    state.selectedIssue = null;
    await loadBoard(true);
  } catch (error) {
    toast(error.message);
  }
}

async function deleteIssue() {
  const issue = state.selectedIssue;
  if (!issue) return;
  if (!window.confirm(`Delete ${issue.identifier}?`)) return;
  try {
    await api(`/issues/${issue.id}`, { method: 'DELETE' });
    toast('Issue deleted');
    $('drawer').classList.add('hidden');
    state.selectedIssue = null;
    await loadBoard(true);
  } catch (error) {
    toast(error.message);
  }
}

async function addComment() {
  const issue = state.selectedIssue;
  if (!issue) return;
  const body = $('comment-body').value.trim();
  if (!body) return;
  try {
    await api(`/issues/${issue.id}/comments`, { method: 'POST', json: { body } });
    await openIssue(issue.id);
  } catch (error) {
    toast(error.message);
  }
}

// --- Live refresh via /sync/rev --------------------------------------------

async function checkRev() {
  if (!state.current) return;
  const scope = `board:${state.current.project.id}`;
  try {
    const data = await api(`/sync/rev?scopes=${encodeURIComponent(scope)}`);
    const next = data && data.revs ? data.revs[scope] : '0';
    if (state.rev !== null && next !== state.rev) {
      await loadBoard(false);
    }
    state.rev = next;
  } catch (_) {
    // Polling errors stay silent.
  }
}

function startPolling() {
  stopPolling();
  state.pollTimer = setInterval(() => {
    if (!document.hidden) checkRev();
  }, 8000);
}

function stopPolling() {
  if (state.pollTimer) clearInterval(state.pollTimer);
  state.pollTimer = null;
}

// --- Start -----------------------------------------------------------------

(async function start() {
  const config = await api('/auth-config').catch(() => null);
  if (config && config.hasUsers === false) {
    setAuthTab('signup');
  } else {
    setAuthTab('signin');
  }
  await boot();
})();
