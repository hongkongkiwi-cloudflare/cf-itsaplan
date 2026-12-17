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
  manage: null,
  manageWorkspaceId: null,
  manageTeamId: null,
  docCollabTimer: null,
  settingsSection: 'general',
  dashboardId: null,
  inboxFilter: 'all',
  inboxSelected: null,
  pendingPath: null,
};

const $ = (id) => document.getElementById(id);

// --- Theme -----------------------------------------------------------------

function currentTheme() {
  return localStorage.getItem('itsaplan-theme') || 'system';
}

function applyTheme(theme) {
  const dark =
    theme === 'dark' ||
    (theme === 'system' && window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches);
  document.documentElement.classList.toggle('dark', dark);
}

function setTheme(theme) {
  localStorage.setItem('itsaplan-theme', theme);
  applyTheme(theme);
}

applyTheme(currentTheme());
if (window.matchMedia) {
  window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
    if (currentTheme() === 'system') applyTheme('system');
  });
}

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
  state.manage = null;
  state.manageWorkspaceId = null;
  state.manageTeamId = null;
  if (state.docCollabTimer) clearInterval(state.docCollabTimer);
  state.docCollabTimer = null;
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
    else if (tab === 'cycles') await renderCycles();
    else if (tab === 'initiatives') await renderInitiatives();
    else if (tab === 'dashboards') await renderDashboardEditor();
    else if (tab === 'schedules') await renderSchedules();
    else if (tab === 'members') await renderMembers();
    else if (tab === 'mcp') await renderMcp();
    else if (tab === 'notes') await renderNotes();
    else if (tab === 'analytics') await renderAnalytics();
    else if (tab === 'notifications') await renderInbox();
    else if (tab === 'settings') await renderProjectSettings();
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
  let session = null;
  let sessionError = '';
  if (!doc.isLocked) {
    try {
      session = await api(`/documents/${id}/session`, { method: 'POST' });
    } catch (error) {
      sessionError = error.message;
    }
  }
  const editor = $('doc-editor');
  editor.classList.remove('hidden');
  editor.innerHTML = `
    <div class="stack">
      <label>Title <input id="doc-title" value="${esc(doc.title)}" maxlength="200" ${doc.isLocked ? 'disabled' : ''} /></label>
      <label>Content <textarea id="doc-content" rows="12" ${doc.isLocked ? 'disabled' : ''}>${esc(doc.content || '')}</textarea></label>
      <div class="row">
        <button id="doc-save" class="primary" type="button" ${doc.isLocked ? 'disabled' : ''}>Save</button>
        <button id="doc-lock" type="button">${doc.isLocked ? 'Unlock' : 'Lock'}</button>
        <button id="doc-delete" class="danger" type="button">Delete</button>
      </div>
      <p id="doc-collab-status" class="muted">${doc.isLocked ? 'This document is locked.' : session ? `Collaboration session active (version ${session.version}).` : esc(sessionError || 'Realtime collaboration unavailable.')}</p>
    </div>
    <div class="stack">
      <h4>Access</h4>
      <label class="row"><input id="doc-private" type="checkbox" ${doc.isPrivate ? 'checked' : ''} /> <span>Private document</span></label>
      <div id="doc-candidates" class="stack compact"></div>
      <button id="doc-access-save" type="button">Save access</button>
    </div>
    <div class="stack">
      <h4>Assets</h4>
      <input id="doc-asset-file" type="file" />
      <button id="doc-asset-upload" type="button" ${doc.isLocked ? 'disabled' : ''}>Upload asset</button>
      <div class="row">
        <input id="doc-asset-url" placeholder="Import from URL" />
        <button id="doc-asset-import" type="button" ${doc.isLocked ? 'disabled' : ''}>Import URL</button>
      </div>
      <div id="doc-asset-list" class="stack compact"></div>
    </div>`;

  const candidates = await api(`/documents/${id}/access-candidates`).catch(() => []);
  const selected = new Set(doc.memberIds || []);
  $('doc-candidates').innerHTML = candidates.length
    ? candidates.map((c) => `<label class="row"><input type="checkbox" data-candidate="${esc(c.userId)}" ${selected.has(c.userId) ? 'checked' : ''} /> <span>${esc(c.name)} (${esc(c.email)})</span></label>`).join('')
    : '<p class="muted">No other members available.</p>';

  $('doc-save').addEventListener('click', async () => {
    const title = $('doc-title').value;
    const content = $('doc-content').value;
    try {
      if (session) {
        const data = await api(`/documents/${id}/steps`, {
          method: 'POST',
          json: { epoch: session.epoch, version: session.version, clientId: 'web', content, title, steps: [{ type: 'replace', content, title }] },
        });
        session.version = data.version;
        doc.revision = data.documentVersion;
        $('doc-collab-status').textContent = `Saved (version ${session.version}).`;
      } else {
        const updated = await api(`/documents/${id}`, { method: 'PATCH', json: { title, content } });
        if (updated && updated.revision) doc.revision = updated.revision;
      }
      toast('Document saved');
    } catch (error) {
      toast(error.message);
    }
  });

  $('doc-lock').addEventListener('click', async () => {
    try {
      const locked = !$('doc-lock').textContent.includes('Unlock');
      await api(`/documents/${id}/${locked ? 'lock' : 'unlock'}`, { method: 'POST', json: { version: doc.revision } });
      await openDocument(id);
    } catch (error) { toast(error.message); }
  });

  $('doc-delete').addEventListener('click', async () => {
    if (!window.confirm(`Delete ${doc.title}?`)) return;
    try {
      await api(`/documents/${id}`, { method: 'DELETE' });
      if (state.docCollabTimer) clearInterval(state.docCollabTimer);
      await renderDocuments();
    } catch (error) { toast(error.message); }
  });

  $('doc-access-save').addEventListener('click', async () => {
    const isPrivate = $('doc-private').checked;
    const memberIds = isPrivate
      ? Array.from(document.querySelectorAll('#doc-candidates input[data-candidate]:checked')).map((c) => c.dataset.candidate)
      : [];
    try {
      await api(`/documents/${id}/access`, { method: 'POST', json: { isPrivate, memberIds } });
      toast('Access saved');
      await openDocument(id);
    } catch (error) { toast(error.message); }
  });

  async function refreshAssets() {
    const assets = (await api(`/documents/${id}/assets`)) || [];
    $('doc-asset-list').innerHTML = assets.length
      ? assets.map((a) => `<div class="asset-row"><span>${esc(a.name)} <span class="muted">(${Math.ceil((a.size || 0) / 1024)} KB)</span></span><span class="row"><button type="button" data-asset-view="${esc(a.publicId)}">View</button><button type="button" class="danger" data-asset-del="${esc(a.publicId)}">Delete</button></span></div>`).join('')
      : '<p class="muted">No assets yet.</p>';
    $('doc-asset-list').querySelectorAll('button[data-asset-view]').forEach((b) => b.addEventListener('click', async () => {
      try {
        const detail = await api(`/documents/${id}/assets/${encodeURIComponent(b.dataset.assetView)}/view`);
        if (detail.text !== undefined) window.alert(detail.text.slice(0, 4000));
        else window.open(detail.url, '_blank', 'noopener');
      } catch (error) { toast(error.message); }
    }));
    $('doc-asset-list').querySelectorAll('button[data-asset-del]').forEach((b) => b.addEventListener('click', async () => {
      if (!window.confirm('Delete this asset?')) return;
      try {
        await api(`/documents/${id}/assets/${encodeURIComponent(b.dataset.assetDel)}`, { method: 'DELETE' });
        await refreshAssets();
      } catch (error) { toast(error.message); }
    }));
  }

  $('doc-asset-upload').addEventListener('click', async () => {
    const file = $('doc-asset-file').files[0];
    if (!file) { toast('Choose a file first'); return; }
    try {
      const res = await fetch(`/documents/${id}/assets?name=${encodeURIComponent(file.name)}&contentType=${encodeURIComponent(file.type || 'application/octet-stream')}`, { method: 'POST', body: file, credentials: 'include' });
      if (!res.ok) throw new Error((await res.json().catch(() => ({}))).error || 'Upload failed');
      await refreshAssets();
    } catch (error) { toast(error.message); }
  });

  $('doc-asset-import').addEventListener('click', async () => {
    const url = $('doc-asset-url').value.trim();
    if (!url) { toast('Enter a URL'); return; }
    try {
      await api(`/documents/${id}/assets/import`, { method: 'POST', json: { url, filename: url.split('/').pop() || 'asset' } });
      $('doc-asset-url').value = '';
      await refreshAssets();
    } catch (error) { toast(error.message); }
  });

  await refreshAssets();
  if (state.docCollabTimer) clearInterval(state.docCollabTimer);
  state.docCollabTimer = null;
  if (session) {
    state.docCollabTimer = setInterval(async () => {
      if (document.hidden || state.tab !== 'documents') return;
      try {
        const data = await api(`/documents/${id}/steps?epoch=${encodeURIComponent(session.epoch)}&version=${session.version}`);
        if (data.steps && data.steps.length) {
          session.version = data.version;
          const latest = data.steps[data.steps.length - 1];
          if (latest.step && typeof latest.step.content === 'string' && latest.step.clientId !== 'web') {
            $('doc-content').value = latest.step.content;
            if (latest.step.title) $('doc-title').value = latest.step.title;
          }
          $('doc-collab-status').textContent = `Collaboration session active (version ${session.version}).`;
        }
      } catch (error) {
        $('doc-collab-status').textContent = error.message;
      }
    }, 3000);
  }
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

async function renderCycles() {
  const pathKey = encodeURIComponent(state.current.project.pathKey);
  const cycles = (await api(`/projects/${pathKey}/cycles`)) || [];
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Cycles</h3>
      <form id="cycle-form" class="row">
        <input name="name" placeholder="Cycle name" required maxlength="80" />
        <input name="startsAt" type="date" />
        <input name="endsAt" type="date" />
        <button type="submit">Create cycle</button>
      </form>
      <div class="stack compact">
        ${cycles.map((c) => `<div class="asset-row"><span>#${c.number} ${esc(c.name)} ${c.startsAt ? `· ${esc(String(c.startsAt).slice(0, 10))}` : ''}${c.endsAt ? ` → ${esc(String(c.endsAt).slice(0, 10))}` : ''}</span><button type="button" class="danger" data-del-cycle="${c.id}">Delete</button></div>`).join('') || '<p class="muted">No cycles yet.</p>'}
      </div>
    </div>`;
  $('cycle-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    const body = { name: String(form.get('name') || '') };
    const startsAt = String(form.get('startsAt') || '').trim();
    const endsAt = String(form.get('endsAt') || '').trim();
    if (startsAt) body.startsAt = startsAt;
    if (endsAt) body.endsAt = endsAt;
    try {
      await api(`/projects/${pathKey}/cycles`, { method: 'POST', json: body });
      await renderCycles();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-del-cycle]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this cycle?')) return;
    try {
      await api(`/cycles/${b.dataset.delCycle}`, { method: 'DELETE' });
      await renderCycles();
    } catch (error) { toast(error.message); }
  }));
}

async function renderInitiatives() {
  const workspaceId = state.current.project.workspaceId;
  const items = (await api(`/workspaces/${workspaceId}/initiatives`)) || [];
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Initiatives</h3>
      <form id="initiative-form" class="row">
        <input name="title" placeholder="Initiative title" required maxlength="160" />
        <input name="description" placeholder="Description" />
        <button type="submit">Create initiative</button>
      </form>
      <div class="stack compact">
        ${items.map((i) => `<div class="asset-row"><span>${esc(i.title)} · ${esc(i.status || 'active')}</span><button type="button" class="danger" data-del-initiative="${i.id}">Delete</button></div>`).join('') || '<p class="muted">No initiatives yet.</p>'}
      </div>
    </div>`;
  $('initiative-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/workspaces/${workspaceId}/initiatives`, {
        method: 'POST',
        json: { title: String(form.get('title') || ''), description: String(form.get('description') || '') },
      });
      await renderInitiatives();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-del-initiative]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this initiative?')) return;
    try {
      await api(`/initiatives/${b.dataset.delInitiative}`, { method: 'DELETE' });
      await renderInitiatives();
    } catch (error) { toast(error.message); }
  }));
}

async function renderDashboards() {
  const pathKey = encodeURIComponent(state.current.project.pathKey);
  const dashboards = (await api(`/projects/${pathKey}/dashboards`)) || [];
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Dashboards</h3>
      <form id="dashboard-form" class="row">
        <input name="name" placeholder="Dashboard name" required maxlength="120" />
        <button type="submit">Create dashboard</button>
      </form>
      <div class="stack compact">
        ${dashboards.map((d) => `<div class="asset-row"><span>${esc(d.name)}</span><button type="button" class="danger" data-del-dashboard="${d.id}">Delete</button></div>`).join('') || '<p class="muted">No dashboards yet.</p>'}
      </div>
    </div>`;
  $('dashboard-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/dashboards`, { method: 'POST', json: { name: String(form.get('name') || '') } });
      await renderDashboards();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-del-dashboard]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this dashboard?')) return;
    try {
      await api(`/dashboards/${b.dataset.delDashboard}`, { method: 'DELETE' });
      await renderDashboards();
    } catch (error) { toast(error.message); }
  }));
}

async function renderSchedules() {
  const pathKey = encodeURIComponent(state.current.project.pathKey);
  const [schedules, agents] = await Promise.all([
    api(`/projects/${pathKey}/agent-schedules`),
    api(`/projects/${pathKey}/ai-agents/options`).catch(() => []),
  ]);
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Agent schedules</h3>
      <form id="schedule-tab-form" class="stack compact">
        <div class="row">
          <select name="agentId" required>${(agents || []).map((a) => `<option value="${a.id}">${esc(a.name)}</option>`).join('')}</select>
          <input name="name" placeholder="Schedule name" required />
          <input name="cron" value="0 9 * * 1" placeholder="Cron" required />
          <input name="timezone" value="UTC" placeholder="Timezone" />
        </div>
        <div class="row">
          <input name="prompt" placeholder="Prompt" required />
          <button type="submit">Create schedule</button>
        </div>
      </form>
      <div class="stack compact">
        ${(schedules || []).map((s) => `<div class="asset-row"><span>${esc(s.name)} · <code>${esc(s.cron)}</code> · ${s.enabled ? 'enabled' : 'paused'}</span><button type="button" class="danger" data-del-schedule-tab="${s.id}">Delete</button></div>`).join('') || '<p class="muted">No schedules yet.</p>'}
      </div>
    </div>`;
  $('schedule-tab-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    if (!agents || !agents.length) { toast('Create an AI agent first under Teams'); return; }
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/agent-schedules`, {
        method: 'POST',
        json: {
          agentId: Number(form.get('agentId')),
          name: String(form.get('name') || ''),
          prompt: String(form.get('prompt') || ''),
          cron: String(form.get('cron') || '0 9 * * 1'),
          timezone: String(form.get('timezone') || 'UTC'),
        },
      });
      await renderSchedules();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-del-schedule-tab]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this schedule?')) return;
    try {
      await api(`/projects/${pathKey}/agent-schedules/${b.dataset.delScheduleTab}`, { method: 'DELETE' });
      await renderSchedules();
    } catch (error) { toast(error.message); }
  }));
}

async function renderMembers() {
  const pathKey = encodeURIComponent(state.current.project.pathKey);
  const members = (await api(`/projects/${pathKey}/members`)) || [];
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Project members</h3>
      <div class="stack compact">
        ${members.map((m) => `<div class="asset-row"><span>${esc(m.name)} (${esc(m.email)}) · ${esc(m.role)}${m.roleName ? ` · ${esc(m.roleName)}` : ''}</span><span class="row"><select data-project-member-role="${esc(m.userId)}">${['owner', 'member'].map((r) => `<option value="${r}" ${m.role === r ? 'selected' : ''}>${r}</option>`).join('')}</select><button type="button" class="danger" data-del-project-member="${esc(m.userId)}">Remove</button></span></div>`).join('') || '<p class="muted">No members yet.</p>'}
      </div>
      <form id="project-member-add" class="row">
        <input name="email" type="email" placeholder="Member email" required />
        <select name="role"><option value="member">member</option><option value="owner">owner</option></select>
        <button type="submit">Add member</button>
      </form>
    </div>`;
  $('project-member-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/members`, { method: 'POST', json: { email: String(form.get('email') || ''), role: String(form.get('role') || 'member') } });
      await renderMembers();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('select[data-project-member-role]').forEach((sel) => sel.addEventListener('change', async () => {
    try {
      await api(`/projects/${pathKey}/members/${encodeURIComponent(sel.dataset.projectMemberRole)}`, { method: 'PATCH', json: { role: sel.value } });
      toast('Role updated');
    } catch (error) { toast(error.message); }
  }));
  $('panel').querySelectorAll('button[data-del-project-member]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Remove this member?')) return;
    try {
      await api(`/projects/${pathKey}/members/${encodeURIComponent(b.dataset.delProjectMember)}`, { method: 'DELETE' });
      await renderMembers();
    } catch (error) { toast(error.message); }
  }));
}

async function renderMcp() {
  const endpoint = `${window.location.origin}/mcp`;
  const discovery = `${window.location.origin}/.well-known/oauth-protected-resource/mcp`;
  $('panel').innerHTML = `
    <div class="stack">
      <h3>MCP</h3>
      <p class="muted">Connect an MCP client (Claude, ChatGPT or another MCP tool) to this workspace. The client uses OAuth 2.1 with discovery; you approve access on the consent screen.</p>
      <div class="comment"><div class="comment-meta">Server URL</div><p><code>${esc(endpoint)}</code></p></div>
      <div class="comment"><div class="comment-meta">OAuth resource metadata</div><p><code>${esc(discovery)}</code></p></div>
      <div class="row">
        <a class="button" href="/api/docs" target="_blank" rel="noopener">Open API docs</a>
        <a class="button" href="/openapi.json" target="_blank" rel="noopener">OpenAPI document</a>
      </div>
      <p class="muted">MCP access is controlled per team (MCP enabled) and per project (MCP enabled). Connected applications can be revoked under Account and security.</p>
    </div>`;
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

async function renderInbox() {
  const all = (await api('/notifications?limit=100')) || [];
  const filters = [
    ['all', 'All'],
    ['unread', 'Unread'],
    ['assigned', 'Assigned'],
    ['mentioned', 'Mentions'],
    ['commented', 'Comments'],
    ['state_changed', 'State changes'],
  ];
  const matches = (n) => {
    if (state.inboxFilter === 'all') return true;
    if (state.inboxFilter === 'unread') return !n.read;
    return n.kind === state.inboxFilter;
  };
  const list = all.filter(matches);
  if (state.inboxSelected && !list.some((n) => n.id === state.inboxSelected)) {
    state.inboxSelected = list.length ? list[0].id : null;
  }
  if (!state.inboxSelected && list.length) state.inboxSelected = list[0].id;
  const selected = list.find((n) => n.id === state.inboxSelected) || null;
  $('panel').innerHTML = `
    <div class="page">
      <div class="page-head">
        <div>
          <h3>Inbox</h3>
          <p class="muted">${all.filter((n) => !n.read).length} unread of ${all.length} notifications.</p>
        </div>
        <div class="row auto">
          <button id="notif-read-all" type="button">Mark all read</button>
          <button id="notif-clear-all" type="button" class="danger">Clear all</button>
        </div>
      </div>
      <div class="filter-row">
        ${filters.map(([key, label]) => `<button type="button" class="filter-chip ${state.inboxFilter === key ? 'active' : ''}" data-inbox-filter="${key}">${esc(label)}</button>`).join('')}
      </div>
      <div class="inbox">
        <div class="inbox-list">
          ${list.length
            ? list
                .map(
                  (n) => `<button type="button" class="inbox-item ${n.read ? '' : 'unread'} ${n.id === state.inboxSelected ? 'active' : ''}" data-inbox-item="${n.id}">
                    <span class="inbox-title">${esc(n.title)}</span>
                    <span class="inbox-meta">${esc(String(n.kind || '').replace('_', ' '))} · ${esc(formatDate(n.createdAt))}</span>
                  </button>`,
                )
                .join('')
            : '<div class="empty-state">Nothing here.</div>'}
        </div>
        <div class="inbox-detail">
          ${selected
            ? `<div class="stack">
                <div class="row spread">
                  <span class="tag">${esc(String(selected.kind || '').replace('_', ' '))}</span>
                  <span class="muted" style="font-size:12px">${esc(formatDate(selected.createdAt))}</span>
                </div>
                <h4 style="font-size:16px">${esc(selected.title)}</h4>
                <p class="muted" style="white-space:pre-wrap;margin:0">${esc(selected.body || 'No extra details.')}</p>
                <div class="row auto" style="flex-wrap:wrap">
                  ${selected.read ? '' : `<button type="button" class="primary" data-inbox-read="${selected.id}">Mark read</button>`}
                  <button type="button" data-inbox-snooze="${selected.id}" data-hours="1">Snooze 1h</button>
                  <button type="button" data-inbox-snooze="${selected.id}" data-hours="24">Snooze 1d</button>
                  ${selected.issueId ? `<button type="button" data-inbox-open="${selected.issueId}">Open issue</button>` : ''}
                  <button type="button" class="danger" data-inbox-delete="${selected.id}">Delete</button>
                </div>
              </div>`
            : '<div class="empty-state">Select a notification to read it.</div>'}
        </div>
      </div>
    </div>`;
  $('panel').querySelectorAll('button[data-inbox-filter]').forEach((b) =>
    b.addEventListener('click', () => {
      state.inboxFilter = b.dataset.inboxFilter;
      state.inboxSelected = null;
      renderInbox().catch((error) => toast(error.message));
    }),
  );
  $('panel').querySelectorAll('button[data-inbox-item]').forEach((b) =>
    b.addEventListener('click', async () => {
      const id = Number(b.dataset.inboxItem);
      state.inboxSelected = id;
      const item = all.find((n) => n.id === id);
      try {
        if (item && !item.read) await api(`/notifications/${id}/read`, { method: 'POST', json: {} });
      } catch (error) {
        toast(error.message);
      }
      renderInbox().catch((error) => toast(error.message));
    }),
  );
  const refresh = () => renderInbox().catch((error) => toast(error.message));
  $('notif-read-all').addEventListener('click', async () => {
    try {
      await api('/notifications/read-all', { method: 'POST' });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('notif-clear-all').addEventListener('click', async () => {
    if (!window.confirm('Delete all notifications?')) return;
    try {
      await api('/notifications', { method: 'DELETE' });
      state.inboxSelected = null;
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-inbox-read]').forEach((b) => b.addEventListener('click', async () => {
    try {
      await api(`/notifications/${b.dataset.inboxRead}/read`, { method: 'POST', json: {} });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
  $('panel').querySelectorAll('button[data-inbox-snooze]').forEach((b) => b.addEventListener('click', async () => {
    const until = new Date(Date.now() + Number(b.dataset.hours) * 3600 * 1000).toISOString();
    try {
      await api(`/notifications/${b.dataset.inboxSnooze}/snooze`, { method: 'POST', json: { until } });
      toast('Notification snoozed');
      await refresh();
    } catch (error) { toast(error.message); }
  }));
  $('panel').querySelectorAll('button[data-inbox-delete]').forEach((b) => b.addEventListener('click', async () => {
    try {
      await api(`/notifications/${b.dataset.inboxDelete}`, { method: 'DELETE' });
      state.inboxSelected = null;
      await refresh();
    } catch (error) { toast(error.message); }
  }));
  $('panel').querySelectorAll('button[data-inbox-open]').forEach((b) => b.addEventListener('click', async () => {
    try {
      const issue = await api(`/issues/${b.dataset.inboxOpen}`);
      const project = state.projects.find((p) => p.id === issue.projectId);
      if (project) await openProject(project.pathKey);
      await openIssue(Number(b.dataset.inboxOpen));
      await renderInbox();
    } catch (error) { toast(error.message); }
  }));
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
        <button id="issue-share" type="button">Share link</button>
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
  $('issue-share').addEventListener('click', async () => {
    try {
      const share = await api(`/issues/${issue.id}/share`, { method: 'POST', json: {} });
      window.prompt('Public link. Anyone with this link can read the issue.', window.location.origin + share.url);
    } catch (error) { toast(error.message); }
  });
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


// --- Auth extras: OAuth, passkeys, password reset --------------------------

function b64urlToBuf(value) {
  let raw = String(value).replace(/-/g, '+').replace(/_/g, '/');
  while (raw.length % 4) raw += '=';
  const bin = atob(raw);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i += 1) bytes[i] = bin.charCodeAt(i);
  return bytes.buffer;
}

function bufToB64url(buffer) {
  const bytes = new Uint8Array(buffer);
  let bin = '';
  bytes.forEach((b) => { bin += String.fromCharCode(b); });
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

function renderOAuthButtons(config) {
  const el = $('oauth-buttons');
  if (!el) return;
  const buttons = [];
  if (config && config.google) buttons.push('<a class="button" href="/api/auth/oauth/google?redirect=/">Sign in with Google</a>');
  if (config && config.oidc) buttons.push(`<a class="button" href="/api/auth/oauth/oidc?redirect=/">Sign in with ${esc(config.oidcLabel || 'OIDC')}</a>`);
  el.innerHTML = buttons.join('');
}

$('passkey-signin-btn').addEventListener('click', async () => {
  try {
    const email = String(new FormData($('signin-form')).get('email') || '').trim();
    const options = await api('/api/auth/passkey/login/options', { method: 'POST', json: email ? { email } : {} });
    const publicKey = {
      challenge: b64urlToBuf(options.challenge),
      rpId: options.rpId,
      timeout: options.timeout,
      userVerification: options.userVerification,
      allowCredentials: (options.allowCredentials || []).map((c) => ({ type: c.type, id: b64urlToBuf(c.id), transports: c.transports })),
    };
    const credential = await navigator.credentials.get({ publicKey });
    if (!credential) throw new Error('Passkey sign-in was canceled');
    const data = await api('/api/auth/passkey/login/verify', {
      method: 'POST',
      json: {
        credential: {
          id: credential.id,
          rawId: bufToB64url(credential.rawId),
          type: credential.type,
          response: {
            clientDataJSON: bufToB64url(credential.response.clientDataJSON),
            authenticatorData: bufToB64url(credential.response.authenticatorData),
            signature: bufToB64url(credential.response.signature),
            userHandle: credential.response.userHandle ? bufToB64url(credential.response.userHandle) : undefined,
          },
        },
      },
    });
    state.me = data.user;
    await boot();
  } catch (error) {
    authError(error);
  }
});

$('magic-link-btn').addEventListener('click', async () => {
  const email = String(new FormData($('signin-form')).get('email') || '').trim();
  if (!email) { authError(new Error('Enter your email first')); return; }
  try {
    const data = await api('/api/auth/magic-link', { method: 'POST', json: { email } });
    if (data.magicLinkToken) {
      const result = await api(`/api/auth/magic-link/verify?token=${encodeURIComponent(data.magicLinkToken)}`);
      state.me = result.user;
      await boot();
    } else {
      toast('Check your email for the sign-in link');
    }
  } catch (error) { authError(error); }
});

$('forgot-btn').addEventListener('click', async () => {
  const email = window.prompt('Account email');
  if (!email) return;
  try {
    const data = await api('/api/auth/forgot-password', { method: 'POST', json: { email } });
    if (data.resetToken) {
      const password = window.prompt('New password (at least 8 characters)');
      if (!password) return;
      const result = await api('/api/auth/reset-password', { method: 'POST', json: { token: data.resetToken, password } });
      state.me = result.user;
      await boot();
    } else {
      toast('Check your email for the reset link');
    }
  } catch (error) { authError(error); }
});

async function registerPasskey() {
  const name = window.prompt('Passkey name', 'This device');
  if (!name) return;
  const options = await api('/api/auth/passkey/register/options', { method: 'POST', json: {} });
  const publicKey = {
    ...options,
    challenge: b64urlToBuf(options.challenge),
    user: { ...options.user, id: b64urlToBuf(options.user.id) },
    excludeCredentials: (options.excludeCredentials || []).map((c) => ({ type: c.type, id: b64urlToBuf(c.id), transports: c.transports })),
  };
  const credential = await navigator.credentials.create({ publicKey });
  if (!credential) throw new Error('Passkey creation was canceled');
  await api('/api/auth/passkey/register/verify', {
    method: 'POST',
    json: {
      name,
      credential: {
        id: credential.id,
        rawId: bufToB64url(credential.rawId),
        type: credential.type,
        response: {
          clientDataJSON: bufToB64url(credential.response.clientDataJSON),
          attestationObject: bufToB64url(credential.response.attestationObject),
        },
      },
    },
  });
}

// --- Management screens ----------------------------------------------------

document.querySelectorAll('button[data-nav]').forEach((button) => {
  button.addEventListener('click', () => renderManage(button.dataset.nav));
});

const originalBoot = boot;
boot = async function patchedBoot() {
  await originalBoot();
  if ($('owner-nav') && state.me) $('owner-nav').classList.toggle('hidden', state.me.role !== 'god');
  if (state.pendingPath) {
    const next = state.pendingPath;
    state.pendingPath = null;
    window.location.href = next;
  }
};

async function renderManage(view) {
  if (state.docCollabTimer) clearInterval(state.docCollabTimer);
  state.docCollabTimer = null;
  state.tab = 'manage';
  state.manage = view;
  document.querySelectorAll('#main-tabs button[data-tab]').forEach((b) => b.classList.remove('active'));
  $('board').classList.add('hidden');
  $('panel').classList.remove('hidden');
  try {
    if (view === 'workspaces') await renderWorkspacesScreen();
    else if (view === 'teams') await renderTeamsScreen();
    else if (view === 'git') await renderGitScreen();
    else if (view === 'account') await renderAccountScreen();
    else if (view === 'owner') await renderOwnerScreen();
    else if (view === 'chat') await renderChatScreen();
  } catch (error) {
    $('panel').innerHTML = `<p class="error">${esc(error.message)}</p>`;
  }
}

async function renderWorkspacesScreen() {
  const list = (await api('/workspaces')) || [];
  if (!state.manageWorkspaceId && list.length) state.manageWorkspaceId = list[0].id;
  const selected = list.find((w) => w.id === state.manageWorkspaceId) || list[0];
  const detail = selected ? await api(`/workspaces/${selected.id}`) : null;
  const ws = detail ? detail.workspace : null;
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Workspaces</h3>
      <form id="ws-create" class="row">
        <input name="name" placeholder="New workspace name" required maxlength="120" />
        <button type="submit">Create workspace</button>
      </form>
      <div class="row">
        ${list.length ? list.map((w) => `<button class="${w.id === selected.id ? 'primary' : ''}" data-ws="${w.id}" type="button">${esc(w.name)}</button>`).join('') : '<p class="muted">No workspaces yet.</p>'}
      </div>
      ${ws ? `
      <div class="stack">
        <h4>${esc(ws.name)}</h4>
        <form id="ws-update" class="row">
          <input name="name" value="${esc(ws.name)}" required maxlength="120" />
          <select name="teamCreation">
            ${['owner', 'managers', 'members'].map((v) => `<option value="${v}" ${ws.teamCreation === v ? 'selected' : ''}>${v}</option>`).join('')}
          </select>
          <button type="submit">Save</button>
        </form>
        <h4>Managers</h4>
        <div class="stack compact">
          ${(detail.managers || []).map((m) => `<div class="asset-row"><span>${esc(m.name)} (${esc(m.email)}) · ${esc(m.role)}</span><button type="button" class="danger" data-del-manager="${esc(m.userId)}">Remove</button></div>`).join('') || '<p class="muted">No managers.</p>'}
        </div>
        <form id="ws-manager-add" class="row">
          <input name="email" type="email" placeholder="Manager email" required />
          <select name="role"><option value="admin">admin</option><option value="owner">owner</option></select>
          <button type="submit">Add manager</button>
        </form>
        <h4>Teams</h4>
        <div class="stack compact">
          ${(detail.teams || []).map((t) => `<div class="asset-row"><span>${esc(t.name)}</span><span class="key muted">${esc(t.slug || '')}</span></div>`).join('') || '<p class="muted">No teams.</p>'}
        </div>
        <form id="ws-team-create" class="row">
          <input name="name" placeholder="New team name" required maxlength="120" />
          <input name="slug" placeholder="Slug (optional)" />
          <button type="submit">Create team</button>
        </form>
      </div>` : '<p class="muted">Create a workspace to start.</p>'}
    </div>`;
  $('ws-create').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      const created = await api('/workspaces', { method: 'POST', json: { name: String(form.get('name') || '') } });
      state.manageWorkspaceId = created.id;
      await renderWorkspacesScreen();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-ws]').forEach((b) => b.addEventListener('click', () => {
    state.manageWorkspaceId = Number(b.dataset.ws);
    renderWorkspacesScreen();
  }));
  if (!ws) return;
  $('ws-update').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/workspaces/${ws.id}`, { method: 'PATCH', json: { name: String(form.get('name') || ''), teamCreation: String(form.get('teamCreation') || 'members') } });
      toast('Workspace saved');
      await renderWorkspacesScreen();
    } catch (error) { toast(error.message); }
  });
  $('ws-manager-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/workspaces/${ws.id}/managers`, { method: 'POST', json: { email: String(form.get('email') || ''), role: String(form.get('role') || 'admin') } });
      await renderWorkspacesScreen();
    } catch (error) { toast(error.message); }
  });
  $('ws-team-create').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      const team = await api(`/workspaces/${ws.id}/teams`, { method: 'POST', json: { name: String(form.get('name') || ''), slug: String(form.get('slug') || '') || undefined } });
      state.manageTeamId = team.id;
      await renderWorkspacesScreen();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-del-manager]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Remove this manager?')) return;
    try {
      await api(`/workspaces/${ws.id}/managers/${encodeURIComponent(b.dataset.delManager)}`, { method: 'DELETE' });
      await renderWorkspacesScreen();
    } catch (error) { toast(error.message); }
  }));
}

async function renderTeamsScreen() {
  const list = (await api('/teams')) || [];
  if (!state.manageTeamId && list.length) state.manageTeamId = list[0].id;
  const selected = list.find((t) => t.id === state.manageTeamId) || list[0];
  const detail = selected ? await api(`/teams/${selected.id}`) : null;
  const members = selected ? await api(`/teams/${selected.id}/members`) : [];
  const agents = selected ? await api(`/teams/${selected.id}/ai-agents`).catch(() => []) : [];
  const notifySettings = selected ? await api(`/teams/${selected.id}/notification-settings`).catch(() => ({})) : {};
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Teams</h3>
      <div class="row">
        ${list.length ? list.map((t) => `<button class="${selected && t.id === selected.id ? 'primary' : ''}" data-team="${t.id}" type="button">${esc(t.name)} <span class="muted">(${esc(t.workspaceName || '')})</span></button>`).join('') : '<p class="muted">No teams yet.</p>'}
      </div>
      ${detail ? `
      <div class="stack">
        <h4>${esc(detail.name)} · ${esc(detail.slug || '')}</h4>
        <div class="row">
          <span class="muted">Your role: ${esc(detail.role || detail.managerRole || 'member')}</span>
          <label class="row"><input id="team-mcp" type="checkbox" ${detail.mcpEnabled ? 'checked' : ''} /> <span>MCP enabled</span></label>
        </div>
        <h4>Members</h4>
        <div class="stack compact">
          ${(members || []).map((m) => `<div class="asset-row"><span>${esc(m.name)} (${esc(m.email)})</span><span class="row"><select data-member-role="${esc(m.userId)}">${['owner', 'manager', 'member'].map((r) => `<option value="${r}" ${m.role === r ? 'selected' : ''}>${r}</option>`).join('')}</select><button type="button" class="danger" data-del-member="${esc(m.userId)}">Remove</button></span></div>`).join('') || '<p class="muted">No members.</p>'}
        </div>
        <form id="team-member-add" class="row">
          <input name="email" type="email" placeholder="Member email" required />
          <select name="role"><option value="member">member</option><option value="manager">manager</option><option value="owner">owner</option></select>
          <button type="submit">Add member</button>
        </form>
        <h4>AI agents</h4>
        <div class="stack compact">
          ${(agents || []).map((a) => `<div class="asset-row"><span>${esc(a.name)} · ${esc(a.provider)} ${esc(a.model || '')}</span><button type="button" class="danger" data-del-agent="${a.id}">Delete</button></div>`).join('') || '<p class="muted">No agents yet.</p>'}
        </div>
        <form id="agent-create" class="row">
          <input name="name" placeholder="Agent name" required />
          <input name="provider" value="openai" placeholder="Provider" />
          <input name="model" placeholder="Model" />
          <button type="submit">Create agent</button>
        </form>
        <h4>Notification settings</h4>
        <div class="row">
          ${[['email', 'Email'], ['push', 'Web Push'], ['slack', 'Slack'], ['discord', 'Discord'], ['mattermost', 'Mattermost'], ['telegram', 'Telegram']].map(([channel, label]) => `<label class="row"><input type="checkbox" data-team-notify="${channel}" ${notifySettings[channel] && notifySettings[channel].enabled ? 'checked' : ''} /> <span>${label}</span></label>`).join('')}
        </div>
      </div>` : ''}
    </div>`;
  $('panel').querySelectorAll('button[data-team]').forEach((b) => b.addEventListener('click', () => {
    state.manageTeamId = Number(b.dataset.team);
    renderTeamsScreen();
  }));
  if (!detail) return;
  $('team-mcp').addEventListener('change', async (event) => {
    try {
      await api(`/teams/${detail.id}`, { method: 'PATCH', json: { mcpEnabled: event.target.checked } });
      toast('Team saved');
    } catch (error) { toast(error.message); }
  });
  $('team-member-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/teams/${detail.id}/members`, { method: 'POST', json: { email: String(form.get('email') || ''), role: String(form.get('role') || 'member') } });
      await renderTeamsScreen();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('select[data-member-role]').forEach((sel) => sel.addEventListener('change', async () => {
    try {
      await api(`/teams/${detail.id}/members/${encodeURIComponent(sel.dataset.memberRole)}`, { method: 'PATCH', json: { role: sel.value } });
      toast('Role updated');
    } catch (error) { toast(error.message); }
  }));
  $('panel').querySelectorAll('button[data-del-member]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Remove this member?')) return;
    try {
      await api(`/teams/${detail.id}/members/${encodeURIComponent(b.dataset.delMember)}`, { method: 'DELETE' });
      await renderTeamsScreen();
    } catch (error) { toast(error.message); }
  }));
  $('agent-create').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/teams/${detail.id}/ai-agents`, { method: 'POST', json: { name: String(form.get('name') || ''), provider: String(form.get('provider') || 'openai'), model: String(form.get('model') || '') } });
      await renderTeamsScreen();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-del-agent]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this agent?')) return;
    try {
      await api(`/teams/${detail.id}/ai-agents/${b.dataset.delAgent}`, { method: 'DELETE' });
      await renderTeamsScreen();
    } catch (error) { toast(error.message); }
  }));
  $('panel').querySelectorAll('input[data-team-notify]').forEach((el) => el.addEventListener('change', async () => {
    try {
      await api(`/teams/${detail.id}/notification-settings`, { method: 'PATCH', json: { [el.dataset.teamNotify]: { enabled: el.checked } } });
      toast('Notification settings saved');
    } catch (error) { toast(error.message); }
  }));
}

async function renderGitScreen() {
  const teams = (await api('/teams')) || [];
  if (!state.manageTeamId && teams.length) state.manageTeamId = teams[0].id;
  const team = teams.find((t) => t.id === state.manageTeamId) || teams[0];
  const connections = team ? (await api(`/teams/${team.id}/git-connections`).catch(() => [])) : [];
  let repos = [];
  if (state.current) repos = (await api(`/projects/${encodeURIComponent(state.current.project.pathKey)}/repositories`).catch(() => [])) || [];
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Git connections</h3>
      <div class="row">
        ${teams.map((t) => `<button class="${team && t.id === team.id ? 'primary' : ''}" data-git-team="${t.id}" type="button">${esc(t.name)}</button>`).join('') || '<p class="muted">No teams.</p>'}
      </div>
      ${team ? `
      <div class="stack">
        <div class="row">
          <a class="button" href="/teams/${team.id}/git-connections/oauth/start?redirect=/&provider=github">Connect GitHub</a>
          <a class="button" href="/teams/${team.id}/git-connections/oauth/start?redirect=/&provider=gitlab">Connect GitLab</a>
        </div>
        <div class="stack compact">
          ${(connections || []).map((c) => `<div class="asset-row"><span>${esc(c.name)} · ${esc(c.provider)}</span><button type="button" class="danger" data-del-conn="${c.id}">Disconnect</button></div>`).join('') || '<p class="muted">No git connections for this team.</p>'}
        </div>
      </div>` : ''}
      ${state.current ? `
      <div class="stack">
        <h4>Repositories for ${esc(state.current.project.key)}</h4>
        <form id="repo-add" class="row">
          <input name="repository" placeholder="owner/name" required />
          <button type="submit">Connect repository</button>
        </form>
        <div class="stack compact">
          ${(repos || []).map((r) => `<div class="asset-row"><span>${esc(r.repository)}</span><span class="row"><button type="button" data-sync-repo="${r.id}">Sync PRs</button><button type="button" class="danger" data-del-repo="${r.id}">Disconnect</button></span></div>`).join('') || '<p class="muted">No repositories connected.</p>'}
        </div>
      </div>` : ''}
    </div>`;
  $('panel').querySelectorAll('button[data-git-team]').forEach((b) => b.addEventListener('click', () => {
    state.manageTeamId = Number(b.dataset.gitTeam);
    renderGitScreen();
  }));
  $('panel').querySelectorAll('button[data-del-conn]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Disconnect this git connection?')) return;
    try {
      await api(`/teams/${team.id}/git-connections/${b.dataset.delConn}`, { method: 'DELETE' });
      await renderGitScreen();
    } catch (error) { toast(error.message); }
  }));
  if (state.current) {
    $('repo-add').addEventListener('submit', async (event) => {
      event.preventDefault();
      const form = new FormData(event.target);
      try {
        await api(`/projects/${encodeURIComponent(state.current.project.pathKey)}/repositories`, { method: 'POST', json: { repository: String(form.get('repository') || '') } });
        await renderGitScreen();
      } catch (error) { toast(error.message); }
    });
    $('panel').querySelectorAll('button[data-sync-repo]').forEach((b) => b.addEventListener('click', async () => {
      try {
        const result = await api(`/projects/${encodeURIComponent(state.current.project.pathKey)}/repositories/${b.dataset.syncRepo}/sync`, { method: 'POST' });
        toast(`Synced ${result.pulls} PRs, linked ${result.linked}`);
      } catch (error) { toast(error.message); }
    }));
    $('panel').querySelectorAll('button[data-del-repo]').forEach((b) => b.addEventListener('click', async () => {
      if (!window.confirm('Disconnect this repository?')) return;
      try {
        await api(`/projects/${encodeURIComponent(state.current.project.pathKey)}/repositories/${b.dataset.delRepo}`, { method: 'DELETE' });
        await renderGitScreen();
      } catch (error) { toast(error.message); }
    }));
  }
}

const NOTIFY_CHANNELS = [
  ['email', 'Email'],
  ['push', 'Web Push'],
  ['slack', 'Slack'],
  ['discord', 'Discord'],
  ['telegram', 'Telegram'],
];
const NOTIFY_EVENTS = [
  ['assigned', 'Assigned'],
  ['mentioned', 'Mentioned'],
  ['commented', 'Commented'],
  ['state_changed', 'State changed'],
  ['reacted', 'Reacted'],
];

function notifyMatrixHtml(defaults, prefix) {
  return NOTIFY_CHANNELS.map(([channel, label]) => `
    <div class="asset-row">
      <strong>${esc(label)}</strong>
      <span class="row">
        ${NOTIFY_EVENTS.map(([event, eventLabel]) => `<label class="row"><input type="checkbox" data-notify-channel="${channel}" data-notify-event="${event}" data-notify-prefix="${prefix}" ${defaults && defaults[`${channel}Events`] && defaults[`${channel}Events`][event] ? 'checked' : ''} /> <span>${esc(eventLabel)}</span></label>`).join('')}
      </span>
    </div>`).join('');
}

function readNotifyMatrix(prefix) {
  const result = {};
  for (const [channel] of NOTIFY_CHANNELS) {
    const events = {};
    for (const [event] of NOTIFY_EVENTS) events[event] = false;
    result[`${channel}Events`] = events;
  }
  document.querySelectorAll(`input[data-notify-prefix="${prefix}"]`).forEach((el) => {
    const key = `${el.dataset.notifyChannel}Events`;
    if (!result[key]) result[key] = {};
    result[key][el.dataset.notifyEvent] = el.checked;
  });
  return result;
}

async function renderAccountScreen() {
  const [me, prefs, keys, passkeys, push, connected, notifyPrefs] = await Promise.all([
    api('/me'),
    api('/account/preferences'),
    api('/account/api-keys'),
    api('/account/passkeys'),
    api('/push/config').catch(() => ({ enabled: false })),
    api('/account/connected-apps').catch(() => []),
    api('/account/notification-preferences').catch(() => ({ defaults: {}, projects: {} })),
  ]);
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Account and security</h3>
      <div class="comment"><strong>${esc(me.name)}</strong><p class="muted">${esc(me.email)} · ${me.emailVerified ? 'Email verified' : 'Email not verified'}</p>
        ${me.emailVerified ? '' : '<button id="verify-email-btn" type="button">Send verification email</button>'}
      </div>
      <h4>Preferences</h4>
      <form id="prefs-form" class="row">
        <select name="theme">${['system', 'light', 'dark'].map((v) => `<option value="${v}" ${prefs.theme === v ? 'selected' : ''}>${v}</option>`).join('')}</select>
        <input name="locale" value="${esc(prefs.locale || 'en')}" placeholder="Locale" />
        <button type="submit">Save preferences</button>
      </form>
      <h4>API keys</h4>
      <div class="stack compact">
        ${(keys || []).map((k) => `<div class="asset-row"><span>${esc(k.name)} · ${esc(k.keyPrefix)}</span><button type="button" class="danger" data-del-key="${esc(k.id)}">Revoke</button></div>`).join('') || '<p class="muted">No API keys.</p>'}
      </div>
      <form id="key-create" class="row">
        <input name="name" placeholder="Key name" required maxlength="80" />
        <button type="submit">Create API key</button>
      </form>
      <h4>Passkeys</h4>
      <div class="stack compact">
        ${(passkeys || []).map((p) => `<div class="asset-row"><span>${esc(p.name)}</span><button type="button" class="danger" data-del-passkey="${p.id}">Remove</button></div>`).join('') || '<p class="muted">No passkeys.</p>'}
      </div>
      <button id="passkey-add-btn" type="button">Add passkey</button>
      <h4>Web Push</h4>
      <p class="muted">${push.enabled ? 'Web Push is configured for this instance.' : 'Web Push is not configured.'}</p>
      ${push.enabled ? '<button id="push-enable-btn" type="button">Enable push on this device</button>' : ''}
      <h4>Notification preferences</h4>
      <p class="muted">Choose which issue events reach you on each channel. These are your defaults; project-level overrides are available through the API.</p>
      <div class="stack compact" id="notify-prefs">${notifyMatrixHtml(notifyPrefs.defaults || {}, 'account')}</div>
      <div class="row"><button id="notify-prefs-save" type="button">Save notification preferences</button></div>
      <h4>Connected applications</h4>
      <div class="stack compact">
        ${(connected || []).map((c) => `<div class="asset-row"><span>${esc(c.name)} · connected ${esc(formatDate(c.connectedAt))}${c.lastUsedAt ? ` · last used ${esc(formatDate(c.lastUsedAt))}` : ''}</span><button type="button" class="danger" data-del-connected="${esc(c.clientId)}">Disconnect</button></div>`).join('') || '<p class="muted">No connected applications.</p>'}
      </div>
    </div>`;
  const verifyBtn = $('verify-email-btn');
  if (verifyBtn) verifyBtn.addEventListener('click', async () => {
    try {
      const data = await api('/api/auth/send-verification-email', { method: 'POST', json: {} });
      if (data.token) await api(`/api/auth/verify-email?token=${encodeURIComponent(data.token)}`);
      toast(data.sent ? 'Verification email sent' : data.token ? 'Email verified' : 'Email delivery is not configured');
      await renderAccountScreen();
    } catch (error) { toast(error.message); }
  });
  $('prefs-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api('/account/preferences', { method: 'PATCH', json: { theme: String(form.get('theme') || 'system'), locale: String(form.get('locale') || 'en') } });
      toast('Preferences saved');
    } catch (error) { toast(error.message); }
  });
  $('key-create').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      const created = await api('/account/api-keys', { method: 'POST', json: { name: String(form.get('name') || '') } });
      window.prompt('Copy your new API key now. It will not be shown again.', created.key);
      await renderAccountScreen();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-del-key]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Revoke this API key?')) return;
    try {
      await api(`/account/api-keys/${encodeURIComponent(b.dataset.delKey)}`, { method: 'DELETE' });
      await renderAccountScreen();
    } catch (error) { toast(error.message); }
  }));
  $('notify-prefs-save').addEventListener('click', async () => {
    try {
      await api('/account/notification-preferences', { method: 'PATCH', json: { defaults: readNotifyMatrix('account') } });
      toast('Notification preferences saved');
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-del-connected]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Disconnect this application? Its tokens stop working at once.')) return;
    try {
      await api(`/account/connected-apps/${encodeURIComponent(b.dataset.delConnected)}`, { method: 'DELETE' });
      await renderAccountScreen();
    } catch (error) { toast(error.message); }
  }));
  $('passkey-add-btn').addEventListener('click', async () => {
    try {
      await registerPasskey();
      toast('Passkey added');
      await renderAccountScreen();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-del-passkey]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Remove this passkey?')) return;
    try {
      await api(`/account/passkeys/${b.dataset.delPasskey}`, { method: 'DELETE' });
      await renderAccountScreen();
    } catch (error) { toast(error.message); }
  }));
  if ($('push-enable-btn')) $('push-enable-btn').addEventListener('click', async () => {
    try {
      if (!('serviceWorker' in navigator) || !('PushManager' in window)) throw new Error('Push is not supported in this browser');
      const permission = await Notification.requestPermission();
      if (permission !== 'granted') throw new Error('Notification permission was not granted');
      const reg = await navigator.serviceWorker.ready;
      const sub = await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: b64urlToBuf(push.vapidPublicKey || '') });
      await api('/push/subscriptions', { method: 'POST', json: sub.toJSON() });
      toast('Push enabled on this device');
    } catch (error) { toast(error.message); }
  });
}

async function renderOwnerScreen() {
  if (!state.me || state.me.role !== 'god') {
    $('panel').innerHTML = '<p class="error">Only the instance owner can manage tenants.</p>';
    return;
  }
  const [data, stats, userData, templates] = await Promise.all([
    api('/admin/tenants'),
    api('/god/stats').catch(() => ({})),
    api('/god/users?limit=100').catch(() => ({ users: [], total: 0 })),
    api('/admin/email-templates').catch(() => []),
  ]);
  const tenants = data.tenants || [];
  const users = userData.users || [];
  const emailTemplates = templates || [];
  $('panel').innerHTML = `
    <div class="stack">
      <h3>Instance owner</h3>
      <div class="row">
        ${['users', 'workspaces', 'teams', 'projects', 'issues', 'documents', 'agents'].map((k) => `<span class="muted">${k}: <strong>${Number(stats[k] || 0)}</strong></span>`).join('')}
      </div>
      <h4>Users (${Number(userData.total || users.length)})</h4>
      <div class="stack compact">
        ${users.map((u) => `<div class="asset-row"><span>${esc(u.name)} · ${esc(u.email)}${u.deactivated ? ' · deactivated' : ''}</span><span class="row"><select data-god-role="${esc(u.id)}"><option value="user" ${u.role === 'user' ? 'selected' : ''}>user</option><option value="god" ${u.role === 'god' ? 'selected' : ''}>god</option></select><button type="button" data-god-deactivate="${esc(u.id)}" data-deactivated="${u.deactivated ? '1' : '0'}">${u.deactivated ? 'Reactivate' : 'Deactivate'}</button><button type="button" class="danger" data-god-delete="${esc(u.id)}">Delete</button></span></div>`).join('') || '<p class="muted">No users.</p>'}
      </div>
      <h4>Tenants</h4>
      <form id="tenant-create" class="stack compact">
        <div class="row">
          <input name="id" placeholder="Tenant id (lowercase)" required maxlength="40" />
          <input name="name" placeholder="Tenant name" required />
        </div>
        <div class="row">
          <select name="mode"><option value="shared">shared</option><option value="remote">remote</option><option value="binding">binding</option></select>
          <input name="host" placeholder="Custom host (optional)" />
          <button type="submit">Create tenant</button>
        </div>
      </form>
      <div class="stack compact">
        ${tenants.map((t) => `<div class="asset-row"><span>${esc(t.id)} · ${esc(t.name)} · ${esc(t.mode)} ${t.databaseId ? `(${esc(t.databaseId)})` : ''}</span><span class="row"><button type="button" data-provision="${esc(t.id)}">Provision D1</button><button type="button" class="danger" data-del-tenant="${esc(t.id)}">Delete</button></span></div>`).join('') || '<p class="muted">No tenants yet.</p>'}
      </div>
      <h4>Email templates</h4>
      <p class="muted">Templates control the subject and body of system email. Use placeholders like <code>{{name}}</code>, <code>{{link}}</code>, <code>{{title}}</code> and <code>{{body}}</code>. Disable a template to fall back to the built-in text.</p>
      <div class="stack compact">
        ${emailTemplates.map((t) => `
          <form class="section email-template-form" data-template-key="${esc(t.key)}" style="padding:12px;gap:8px">
            <div class="row spread">
              <strong>${esc(t.name)} <span class="muted">· ${esc(t.key)}</span></strong>
              <label class="inline"><input type="checkbox" name="enabled" ${t.enabled ? 'checked' : ''} /> <span>Enabled</span></label>
            </div>
            <div class="row">
              <input name="name" value="${esc(t.name)}" placeholder="Name" />
              <input name="subject" value="${esc(t.subject)}" placeholder="Subject" required />
            </div>
            <textarea name="body" rows="4" required>${esc(t.body)}</textarea>
            <div class="row auto"><button type="submit" class="primary">Save template</button></div>
          </form>`).join('') || '<p class="muted">No email templates.</p>'}
      </div>
    </div>`;
  $('tenant-create').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    const body = { id: String(form.get('id') || ''), name: String(form.get('name') || ''), mode: String(form.get('mode') || 'shared') };
    const host = String(form.get('host') || '').trim();
    if (host) body.host = host;
    try {
      await api('/admin/tenants', { method: 'POST', json: body });
      await renderOwnerScreen();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-provision]').forEach((b) => b.addEventListener('click', async () => {
    try {
      await api(`/admin/tenants/${encodeURIComponent(b.dataset.provision)}/provision`, { method: 'POST', json: {} });
      toast('Tenant provisioned');
      await renderOwnerScreen();
    } catch (error) { toast(error.message); }
  }));
  $('panel').querySelectorAll('button[data-del-tenant]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this tenant? This cannot be undone.')) return;
    try {
      await api(`/admin/tenants/${encodeURIComponent(b.dataset.delTenant)}`, { method: 'DELETE' });
      await renderOwnerScreen();
    } catch (error) { toast(error.message); }
  }));
  $('panel').querySelectorAll('select[data-god-role]').forEach((sel) => sel.addEventListener('change', async () => {
    try {
      await api(`/god/users/${encodeURIComponent(sel.dataset.godRole)}`, { method: 'PATCH', json: { role: sel.value } });
      toast('User role updated');
    } catch (error) { toast(error.message); await renderOwnerScreen(); }
  }));
  $('panel').querySelectorAll('button[data-god-deactivate]').forEach((b) => b.addEventListener('click', async () => {
    const deactivated = b.dataset.deactivated === '1';
    if (!deactivated && !window.confirm('Deactivate this user? Their sessions end at once.')) return;
    try {
      await api(`/god/users/${encodeURIComponent(b.dataset.godDeactivate)}`, { method: 'PATCH', json: { deactivated: !deactivated } });
      await renderOwnerScreen();
    } catch (error) { toast(error.message); }
  }));
  $('panel').querySelectorAll('button[data-god-delete]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this user? This cannot be undone.')) return;
    try {
      await api(`/god/users/${encodeURIComponent(b.dataset.godDelete)}`, { method: 'DELETE' });
      await renderOwnerScreen();
    } catch (error) { toast(error.message); }
  }));
  $('panel').querySelectorAll('form[data-template-key]').forEach((form) => form.addEventListener('submit', async (event) => {
    event.preventDefault();
    const data = new FormData(form);
    try {
      await api(`/admin/email-templates/${encodeURIComponent(form.dataset.templateKey)}`, {
        method: 'PUT',
        json: {
          name: String(data.get('name') || ''),
          subject: String(data.get('subject') || ''),
          body: String(data.get('body') || ''),
          enabled: form.querySelector('input[name="enabled"]').checked,
        },
      });
      toast('Email template saved');
    } catch (error) { toast(error.message); }
  }));
}

async function renderChatScreen() {
  if (!state.current) {
    $('panel').innerHTML = '<p class="muted">Select a project first.</p>';
    return;
  }
  const pathKey = encodeURIComponent(state.current.project.pathKey);
  const agents = (await api(`/projects/${pathKey}/ai-agents/options`)) || [];
  if (!agents.length) {
    $('panel').innerHTML = '<h3>AI chat</h3><p class="muted">No agents are available for this project. Create one under Teams.</p>';
    return;
  }
  if (!state.manageAgentId || !agents.some((a) => a.id === state.manageAgentId)) state.manageAgentId = agents[0].id;
  const agentId = state.manageAgentId;
  const messages = (await api(`/projects/${pathKey}/ai-agents/${agentId}/chat`)) || [];
  $('panel').innerHTML = `
    <div class="stack">
      <h3>AI chat</h3>
      <div class="row">
        <select id="chat-agent">
          ${agents.map((a) => `<option value="${a.id}" ${a.id === agentId ? 'selected' : ''}>${esc(a.name)}</option>`).join('')}
        </select>
      </div>
      <div id="chat-messages" class="stack compact">
        ${messages.map((m) => `<div class="comment"><div class="comment-meta">${esc(m.role)} · ${esc(m.status)} · ${esc(formatDate(m.createdAt))}</div><p>${esc(m.content)}</p></div>`).join('') || '<p class="muted">No messages yet.</p>'}
      </div>
      <form id="chat-form" class="stack compact">
        <textarea id="chat-content" placeholder="Ask the agent..." required></textarea>
        <div class="row">
          <button type="submit" class="primary">Send</button>
          <button id="chat-cancel" type="button">Cancel run</button>
        </div>
      </form>
      <div id="chat-trace" class="stack compact"></div>
    </div>`;
  $('chat-agent').addEventListener('change', (event) => {
    state.manageAgentId = Number(event.target.value);
    renderChatScreen();
  });
  let activeMessage = null;
  let source = null;
  function closeStream() {
    if (source) source.close();
    source = null;
  }
  $('chat-cancel').addEventListener('click', async () => {
    if (!activeMessage) { toast('No active run'); return; }
    try {
      await api(`/projects/${pathKey}/ai-agents/${agentId}/chat/${activeMessage}/cancel`, { method: 'POST' });
      closeStream();
      activeMessage = null;
      await renderChatScreen();
    } catch (error) { toast(error.message); }
  });
  function streamMessage(messageId) {
    closeStream();
    activeMessage = messageId;
    source = new EventSource(`/projects/${pathKey}/ai-agents/${agentId}/chat/${messageId}/stream?after=0`);
    const trace = $('chat-trace');
    source.onmessage = (event) => {
      try {
        const data = JSON.parse(event.data);
        const line = document.createElement('div');
        line.className = 'activity-item';
        line.textContent = `${data.kind || 'event'}: ${typeof data.data === 'string' ? data.data : JSON.stringify(data.data)}`;
        trace.appendChild(line);
        if (data.kind === 'result' || data.kind === 'error') {
          closeStream();
          activeMessage = null;
          renderChatScreen().then(() => {
            const box = $('chat-messages');
            if (box) box.scrollTop = box.scrollHeight;
          });
        }
      } catch (_) {}
    };
    source.onerror = () => {
      closeStream();
      activeMessage = null;
      toast('Stream disconnected');
    };
  }
  $('chat-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const content = $('chat-content').value.trim();
    if (!content) return;
    try {
      const created = await api(`/projects/${pathKey}/ai-agents/${agentId}/chat`, { method: 'POST', json: { content } });
      await renderChatScreen();
      streamMessage(created.id);
    } catch (error) { toast(error.message); }
  });
}

// --- Dashboard widget editor ------------------------------------------------

function cssVar(name, fallback) {
  const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return value || fallback;
}

const WIDGET_TYPES = [
  ['stats', 'Totals'],
  ['pulse', 'Pulse chart'],
  ['throughput', 'Throughput chart'],
  ['burnup', 'Burnup chart'],
  ['by_column', 'Issues by state'],
  ['by_priority', 'Issues by priority'],
  ['by_type', 'Issues by type'],
  ['by_assignee', 'Issues by assignee'],
  ['recent', 'Recent issues'],
];

function widgetChart(kind, data) {
  const c1 = cssVar('--chart-1', '#6366f1');
  const c2 = cssVar('--chart-2', '#10b981');
  const c3 = cssVar('--chart-3', '#f59e0b');
  if (kind === 'pulse') {
    if (!data.pulse.length) return '<p class="muted">No data</p>';
    return chartSvg([
      { name: 'Created', color: c1, values: data.pulse.map((p) => p.created) },
      { name: 'Completed', color: c2, values: data.pulse.map((p) => p.completed) },
    ]);
  }
  if (kind === 'throughput') {
    if (!data.throughput.length) return '<p class="muted">No data</p>';
    return chartSvg([{ name: 'Completed', color: c2, values: data.throughput.map((p) => p.completed) }]);
  }
  if (kind === 'burnup') {
    if (!data.burnup.length) return '<p class="muted">No data</p>';
    return chartSvg([
      { name: 'Created', color: c1, values: data.burnup.map((p) => p.created) },
      { name: 'Completed', color: c3, values: data.burnup.map((p) => p.completed) },
    ]);
  }
  return '';
}

function dashboardWidgetBody(widget, data) {
  switch (widget.type) {
    case 'stats':
      return `<div class="stat-row">
        ${[['Total', data.stats.total], ['Open', data.stats.open], ['Completed', data.stats.completed], ['Canceled', data.stats.canceled], ['Archived', data.stats.archived]]
          .map(([label, value]) => `<div class="stat"><div class="stat-label">${label}</div><div class="stat-value">${Number(value || 0)}</div></div>`)
          .join('')}
      </div>`;
    case 'by_column':
      return barsHtml(data.breakdown.byColumn);
    case 'by_priority':
      return barsHtml(data.breakdown.byPriority);
    case 'by_type':
      return barsHtml(data.breakdown.byType);
    case 'by_assignee':
      return barsHtml(data.breakdown.byAssignee);
    case 'recent':
      return data.recent.length
        ? `<div class="stack compact">${data.recent
            .slice(0, 8)
            .map((issue) => `<div class="asset-row"><span><span class="issue-id">${esc(issue.identifier)}</span> ${esc(issue.title)}</span><span class="pill ${esc(issue.priority || 'none')}">${esc(issue.priority || 'none')}</span></div>`)
            .join('')}</div>`
        : '<p class="muted">No issues yet.</p>';
    default:
      return widgetChart(widget.type, data);
  }
}

async function renderDashboardEditor() {
  const pathKey = encodeURIComponent(state.current.project.pathKey);
  const dashboards = (await api(`/projects/${pathKey}/dashboards`)) || [];
  if (!state.dashboardId || !dashboards.some((d) => d.id === state.dashboardId)) {
    state.dashboardId = dashboards.length ? dashboards[0].id : null;
  }
  const selected = dashboards.find((d) => d.id === state.dashboardId) || null;
  const editing = Boolean(state.dashboardEditing);
  if (selected && editing && !state.dashboardDraft) {
    state.dashboardDraft = (selected.widgets || []).map((w) => ({ ...w }));
  }
  const widgets = editing ? state.dashboardDraft || [] : selected ? selected.widgets || [] : [];

  let data = null;
  if (widgets.length) {
    const [stats, breakdown, pulse, throughput, burnup, recent] = await Promise.all([
      api(`/projects/${pathKey}/analytics/stats`).catch(() => ({ total: 0, open: 0, completed: 0, canceled: 0, archived: 0 })),
      api(`/projects/${pathKey}/analytics/breakdown`).catch(() => ({})),
      api(`/projects/${pathKey}/analytics/pulse?days=14`).catch(() => []),
      api(`/projects/${pathKey}/analytics/throughput?days=14`).catch(() => []),
      api(`/projects/${pathKey}/analytics/burnup?days=14`).catch(() => []),
      api(`/projects/${pathKey}/issues/board`).catch(() => []),
    ]);
    data = { stats: stats || {}, breakdown: breakdown || {}, pulse: pulse || [], throughput: throughput || [], burnup: burnup || [], recent: recent || [] };
  }

  const widgetHtml = widgets.length
    ? widgets
        .map((widget, index) => `
          <div class="widget ${widget.type === 'stats' || widget.type === 'recent' ? 'wide' : ''}">
            <div class="widget-head">
              <strong>${esc(widget.title || (WIDGET_TYPES.find(([t]) => t === widget.type) || ['', widget.type])[1])}</strong>
              ${editing
                ? `<span class="widget-actions">
                    <button type="button" data-widget-up="${index}" ${index === 0 ? 'disabled' : ''}>↑</button>
                    <button type="button" data-widget-down="${index}" ${index === widgets.length - 1 ? 'disabled' : ''}>↓</button>
                    <button type="button" class="danger" data-widget-remove="${index}">Remove</button>
                  </span>`
                : ''}
            </div>
            ${!editing && data ? dashboardWidgetBody(widget, data) : `<p class="muted">${esc((WIDGET_TYPES.find(([t]) => t === widget.type) || ['', widget.type])[1])}</p>`}
          </div>`)
        .join('')
    : '<div class="empty-state">No widgets yet. Add one to build this dashboard.</div>';

  $('panel').innerHTML = `
    <div class="page">
      <div class="page-head">
        <div>
          <h3>Dashboards</h3>
          <p class="muted">Build views from issue stats, charts and breakdowns for this project.</p>
        </div>
      </div>
      <div class="dashboard-layout">
        <div class="stack compact">
          <div class="dashboard-list">
            ${dashboards.length
              ? dashboards.map((d) => `<button type="button" class="${d.id === state.dashboardId ? 'active' : ''}" data-dashboard="${d.id}">${esc(d.name)}</button>`).join('')
              : '<p class="muted">No dashboards yet.</p>'}
          </div>
          <form id="dashboard-form" class="stack compact">
            <input name="name" placeholder="New dashboard name" required maxlength="120" />
            <button type="submit">Create dashboard</button>
          </form>
        </div>
        <div class="stack">
          ${selected
            ? `<div class="page-head">
                <div>
                  <h4>${esc(selected.name)}</h4>
                </div>
                <div class="row auto">
                  ${editing
                    ? `<button type="button" class="primary" id="dashboard-save">Save widgets</button><button type="button" id="dashboard-cancel">Cancel</button>`
                    : `<button type="button" id="dashboard-edit">Edit widgets</button><button type="button" class="danger" id="dashboard-delete">Delete dashboard</button>`}
                </div>
              </div>
              ${editing
                ? `<div class="widget-editor">
                    <form id="widget-add" class="row">
                      <select name="type">${WIDGET_TYPES.map(([key, label]) => `<option value="${key}">${esc(label)}</option>`).join('')}</select>
                      <input name="title" placeholder="Widget title (optional)" maxlength="80" />
                      <button type="submit">Add widget</button>
                    </form>
                  </div>`
                : ''}
              <div class="widget-grid">${widgetHtml}</div>`
            : '<div class="empty-state">Create a dashboard to start.</div>'}
        </div>
      </div>
    </div>`;

  const refresh = () => renderDashboardEditor().catch((error) => toast(error.message));
  $('dashboard-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      const created = await api(`/projects/${pathKey}/dashboards`, { method: 'POST', json: { name: String(form.get('name') || '') } });
      state.dashboardId = created.id;
      state.dashboardEditing = false;
      state.dashboardDraft = null;
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('panel').querySelectorAll('button[data-dashboard]').forEach((b) => b.addEventListener('click', () => {
    state.dashboardId = Number(b.dataset.dashboard);
    state.dashboardEditing = false;
    state.dashboardDraft = null;
    refresh();
  }));
  if (!selected) return;
  if (!editing) {
    if ($('dashboard-edit')) $('dashboard-edit').addEventListener('click', () => {
      state.dashboardEditing = true;
      state.dashboardDraft = (selected.widgets || []).map((w) => ({ ...w }));
      refresh();
    });
    if ($('dashboard-delete')) $('dashboard-delete').addEventListener('click', async () => {
      if (!window.confirm('Delete this dashboard?')) return;
      try {
        await api(`/dashboards/${selected.id}`, { method: 'DELETE' });
        state.dashboardId = null;
        await refresh();
      } catch (error) { toast(error.message); }
    });
  }
  if (editing) {
    $('dashboard-cancel').addEventListener('click', () => {
      state.dashboardEditing = false;
      state.dashboardDraft = null;
      refresh();
    });
    $('widget-add').addEventListener('submit', (event) => {
      event.preventDefault();
      const form = new FormData(event.target);
      const type = String(form.get('type') || 'stats');
      const title = String(form.get('title') || '').trim();
      state.dashboardDraft.push({ id: `w${Date.now()}`, type, title: title || (WIDGET_TYPES.find(([t]) => t === type) || ['', type])[1] });
      refresh();
    });
    $('panel').querySelectorAll('button[data-widget-remove]').forEach((b) => b.addEventListener('click', () => {
      state.dashboardDraft.splice(Number(b.dataset.widgetRemove), 1);
      refresh();
    }));
    $('panel').querySelectorAll('button[data-widget-up]').forEach((b) => b.addEventListener('click', () => {
      const i = Number(b.dataset.widgetUp);
      if (i > 0) [state.dashboardDraft[i - 1], state.dashboardDraft[i]] = [state.dashboardDraft[i], state.dashboardDraft[i - 1]];
      refresh();
    }));
    $('panel').querySelectorAll('button[data-widget-down]').forEach((b) => b.addEventListener('click', () => {
      const i = Number(b.dataset.widgetDown);
      if (i < state.dashboardDraft.length - 1) [state.dashboardDraft[i + 1], state.dashboardDraft[i]] = [state.dashboardDraft[i], state.dashboardDraft[i + 1]];
      refresh();
    }));
    $('dashboard-save').addEventListener('click', async () => {
      try {
        await api(`/dashboards/${selected.id}`, { method: 'PATCH', json: { widgets: state.dashboardDraft } });
        state.dashboardEditing = false;
        state.dashboardDraft = null;
        toast('Dashboard saved');
        await refresh();
      } catch (error) { toast(error.message); }
    });
  }
}

// --- Project settings (per section) ----------------------------------------

const SETTINGS_SECTIONS = [
  ['general', 'General'],
  ['states', 'States'],
  ['labels', 'Labels'],
  ['issue-types', 'Issue types'],
  ['custom-fields', 'Custom fields'],
  ['templates', 'Issue templates'],
  ['integrations', 'Integrations'],
  ['webhooks', 'Webhooks'],
  ['auto-archive', 'Auto-archive'],
  ['members', 'Members and invites'],
  ['git', 'Git repositories'],
  ['import-export', 'Import and export'],
];

async function settingsGeneral(pathKey, project) {
  const settings = await api(`/projects/${pathKey}/settings`).catch(() => ({}));
  const content = `
    <div class="section">
      <h4>Project details</h4>
      <form id="project-details" class="stack compact">
        <label>Name <input name="name" value="${esc(project.name)}" required maxlength="120" /></label>
        <label>Description <textarea name="description" maxlength="10000">${esc(project.description || '')}</textarea></label>
        <div class="row"><button type="submit" class="primary">Save project</button></div>
      </form>
    </div>
    <div class="section">
      <h4>Project settings</h4>
      <p class="muted">Stored project settings are shown below. Update them with the API or the fields that have forms in other sections.</p>
      <pre style="margin:0;font-size:12px;white-space:pre-wrap;color:var(--muted-foreground)">${esc(JSON.stringify(settings, null, 2))}</pre>
    </div>
    <div class="section">
      <h4>Archive</h4>
      <div class="row auto">
        ${project.archivedAt ? `<button type="button" id="project-restore">Restore project</button>` : `<button type="button" id="project-archive">Archive project</button>`}
        <span class="muted">Archived projects are read-only.</span>
      </div>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('settings-content').innerHTML = content;
  $('project-details').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      const updated = await api(`/projects/${pathKey}`, {
        method: 'PATCH',
        json: { name: String(form.get('name') || ''), description: String(form.get('description') || '') },
      });
      state.current.project.name = updated.name;
      state.current.project.description = updated.description;
      $('project-title').textContent = updated.name;
      await loadProjects();
      toast('Project saved');
      await refresh();
    } catch (error) { toast(error.message); }
  });
  if ($('project-archive')) $('project-archive').addEventListener('click', async () => {
    if (!window.confirm('Archive this project?')) return;
    try {
      await api(`/projects/${pathKey}/archive`, { method: 'POST', json: {} });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  if ($('project-restore')) $('project-restore').addEventListener('click', async () => {
    try {
      await api(`/projects/${pathKey}/restore`, { method: 'POST', json: {} });
      await refresh();
    } catch (error) { toast(error.message); }
  });
}

async function settingsStates(pathKey) {
  const columns = (await api(`/projects/${pathKey}/columns`).catch(() => null)) || state.columns;
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>States</h4>
      <p class="muted">Each state maps to a state type that drives progress and analytics.</p>
      <div class="stack compact">
        ${columns.length
          ? columns.map((c) => `<div class="asset-row"><span><span class="dot ${esc(c.stateType)}" style="display:inline-block;margin-right:6px"></span>${esc(c.name)} <span class="muted">· ${esc(c.stateType)}</span></span><span class="row auto"><button type="button" data-column-rename="${c.id}">Rename</button><button type="button" class="danger" data-column-delete="${c.id}">Delete</button></span></div>`).join('')
          : '<div class="empty-state">No states yet.</div>'}
      </div>
    </div>
    <div class="section">
      <h4>Add state</h4>
      <form id="column-add" class="row">
        <input name="name" placeholder="State name" required maxlength="80" />
        <select name="stateType">${['backlog', 'unstarted', 'started', 'completed', 'canceled'].map((t) => `<option value="${t}">${t}</option>`).join('')}</select>
        <button type="submit" class="primary">Add state</button>
      </form>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('column-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/columns`, { method: 'POST', json: { name: String(form.get('name') || ''), stateType: String(form.get('stateType') || 'unstarted') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('settings-content').querySelectorAll('button[data-column-rename]').forEach((b) => b.addEventListener('click', async () => {
    const column = columns.find((c) => String(c.id) === b.dataset.columnRename);
    const name = window.prompt('State name', column ? column.name : '');
    if (!name || !name.trim()) return;
    try {
      await api(`/columns/${b.dataset.columnRename}`, { method: 'PATCH', json: { name: name.trim() } });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
  $('settings-content').querySelectorAll('button[data-column-delete]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this state? Issues in it must be moved first.')) return;
    try {
      await api(`/columns/${b.dataset.columnDelete}`, { method: 'DELETE' });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
}

async function settingsLabels(pathKey) {
  const labels = (await api(`/projects/${pathKey}/labels`)) || [];
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>Labels</h4>
      <div class="stack compact">
        ${labels.length
          ? labels.map((l) => `<div class="asset-row"><span><span style="display:inline-block;width:10px;height:10px;border-radius:3px;background:${esc(l.color || '#6b7280')};margin-right:7px"></span>${esc(l.name)}</span><button type="button" class="danger" data-label-delete="${l.id}">Delete</button></div>`).join('')
          : '<div class="empty-state">No labels yet.</div>'}
      </div>
    </div>
    <div class="section">
      <h4>Add label</h4>
      <form id="label-add" class="row">
        <input name="name" placeholder="Label name" required maxlength="60" />
        <input name="color" type="color" value="#6366f1" style="max-width:70px" />
        <button type="submit" class="primary">Add label</button>
      </form>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('label-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/labels`, { method: 'POST', json: { name: String(form.get('name') || ''), color: String(form.get('color') || '#6366f1') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('settings-content').querySelectorAll('button[data-label-delete]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this label?')) return;
    try {
      await api(`/labels/${b.dataset.labelDelete}`, { method: 'DELETE' });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
}

async function settingsIssueTypes(pathKey) {
  const types = (await api(`/projects/${pathKey}/issue-types`)) || [];
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>Issue types</h4>
      <div class="stack compact">
        ${types.length
          ? types.map((t) => `<div class="asset-row"><span><span style="display:inline-block;width:10px;height:10px;border-radius:50%;background:${esc(t.color || '#6b7280')};margin-right:7px"></span>${esc(t.name)}</span><button type="button" class="danger" data-type-delete="${t.id}">Delete</button></div>`).join('')
          : '<div class="empty-state">No issue types yet.</div>'}
      </div>
    </div>
    <div class="section">
      <h4>Add issue type</h4>
      <form id="type-add" class="row">
        <input name="name" placeholder="Type name" required maxlength="60" />
        <input name="color" type="color" value="#3b82f6" style="max-width:70px" />
        <button type="submit" class="primary">Add issue type</button>
      </form>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('type-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/issue-types`, { method: 'POST', json: { name: String(form.get('name') || ''), color: String(form.get('color') || '#3b82f6') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('settings-content').querySelectorAll('button[data-type-delete]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this issue type?')) return;
    try {
      await api(`/issue-types/${b.dataset.typeDelete}`, { method: 'DELETE' });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
}

async function settingsCustomFields(pathKey) {
  const fields = (await api(`/projects/${pathKey}/custom-fields`)) || [];
  const fieldTypes = ['text', 'markdown', 'url', 'number', 'boolean', 'date', 'select', 'multi_select', 'member'];
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>Custom fields</h4>
      <div class="stack compact">
        ${fields.length
          ? fields.map((f) => `<div class="asset-row"><span>${esc(f.name)} <span class="muted">· ${esc(f.fieldType)}</span></span><button type="button" class="danger" data-field-delete="${f.id}">Delete</button></div>`).join('')
          : '<div class="empty-state">No custom fields yet.</div>'}
      </div>
    </div>
    <div class="section">
      <h4>Add custom field</h4>
      <form id="field-add" class="row">
        <input name="name" placeholder="Field name" required maxlength="120" />
        <select name="fieldType">${fieldTypes.map((t) => `<option value="${t}">${t}</option>`).join('')}</select>
        <button type="submit" class="primary">Add field</button>
      </form>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('field-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/custom-fields`, { method: 'POST', json: { name: String(form.get('name') || ''), fieldType: String(form.get('fieldType') || 'text') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('settings-content').querySelectorAll('button[data-field-delete]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this field?')) return;
    try {
      await api(`/projects/${pathKey}/custom-fields/${b.dataset.fieldDelete}`, { method: 'DELETE' });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
}

async function settingsTemplates(pathKey) {
  const templates = (await api(`/projects/${pathKey}/issue-templates`)) || [];
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>Issue templates</h4>
      <div class="stack compact">
        ${templates.length
          ? templates.map((t) => `<div class="asset-row"><span><strong>${esc(t.name)}</strong>${t.description ? ` <span class="muted">· ${esc(t.description)}</span>` : ''}</span><button type="button" class="danger" data-template-delete="${t.id}">Delete</button></div>`).join('')
          : '<div class="empty-state">No templates yet.</div>'}
      </div>
    </div>
    <div class="section">
      <h4>Add issue template</h4>
      <form id="template-add" class="stack compact">
        <input name="name" placeholder="Template name" required maxlength="120" />
        <input name="description" placeholder="Description" maxlength="2000" />
        <div class="row"><button type="submit" class="primary">Add template</button></div>
      </form>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('template-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/issue-templates`, { method: 'POST', json: { name: String(form.get('name') || ''), description: String(form.get('description') || '') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('settings-content').querySelectorAll('button[data-template-delete]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this template?')) return;
    try {
      await api(`/projects/${pathKey}/issue-templates/${b.dataset.templateDelete}`, { method: 'DELETE' });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
}

async function settingsIntegrations(teamId) {
  const [catalog, existing] = await Promise.all([
    api(`/teams/${teamId}/integrations/catalog`).catch(() => []),
    api(`/teams/${teamId}/integrations`).catch(() => []),
  ]);
  const providers = (catalog || []).filter((c) => c.kind === 'notify');
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>Connected integrations</h4>
      <div class="stack compact">
        ${(existing || []).length
          ? existing.map((i) => `<div class="asset-row"><span><strong>${esc(i.provider)}</strong>${i.name ? ` <span class="muted">· ${esc(i.name)}</span>` : ''}</span><span class="row auto"><button type="button" data-integration-test="${i.id}">Send test</button><button type="button" class="danger" data-integration-delete="${i.id}">Delete</button></span></div>`).join('')
          : '<div class="empty-state">No integrations connected yet.</div>'}
      </div>
    </div>
    <div class="section">
      <h4>Connect an integration</h4>
      <p class="muted">Pick a provider, follow the steps, then paste its webhook details.</p>
      <div class="integration-grid">
        ${providers.map((provider) => `
          <div class="integration-card">
            <div class="provider-name">${esc(provider.name || provider.provider)}</div>
            <p>${esc(provider.description || '')}</p>
            <button type="button" data-integration-open="${esc(provider.provider)}">Connect ${esc(provider.name || provider.provider)}</button>
            <form class="stack compact hidden" id="integration-form-${esc(provider.provider)}" data-integration-provider="${esc(provider.provider)}">
              <p class="muted" style="font-size:12px">${esc(provider.help || '')}</p>
              <input name="name" placeholder="Display name" value="${esc(provider.name || provider.provider)}" />
              ${(provider.fields || []).map((f) => `<label>${esc(f.label || f.key)} <input name="config_${esc(f.key)}" placeholder="${esc(f.placeholder || '')}" ${f.required ? 'required' : ''} /></label>`).join('')}
              <button type="submit" class="primary">Save integration</button>
            </form>
          </div>`).join('')}
      </div>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('settings-content').querySelectorAll('button[data-integration-open]').forEach((b) => b.addEventListener('click', () => {
    const form = $('integration-form-' + b.dataset.integrationOpen);
    if (form) form.classList.toggle('hidden');
  }));
  $('settings-content').querySelectorAll('form[data-integration-provider]').forEach((form) => form.addEventListener('submit', async (event) => {
    event.preventDefault();
    const provider = providers.find((p) => p.provider === form.dataset.integrationProvider) || { fields: [] };
    const data = new FormData(form);
    const config = {};
    for (const field of provider.fields || []) {
      const value = String(data.get('config_' + field.key) || '').trim();
      if (value) config[field.key] = value;
    }
    try {
      await api(`/teams/${teamId}/integrations`, {
        method: 'POST',
        json: { provider: form.dataset.integrationProvider, name: String(data.get('name') || provider.name || provider.provider), config },
      });
      toast('Integration connected');
      await refresh();
    } catch (error) { toast(error.message); }
  }));
  $('settings-content').querySelectorAll('button[data-integration-test]').forEach((b) => b.addEventListener('click', async () => {
    try {
      await api(`/teams/${teamId}/integrations/${b.dataset.integrationTest}/test`, { method: 'POST', json: {} });
      toast('Test message sent');
    } catch (error) { toast(error.message); }
  }));
  $('settings-content').querySelectorAll('button[data-integration-delete]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this integration?')) return;
    try {
      await api(`/teams/${teamId}/integrations/${b.dataset.integrationDelete}`, { method: 'DELETE' });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
}

async function settingsWebhooks(pathKey) {
  const webhooks = (await api(`/projects/${pathKey}/webhooks`)) || [];
  const events = ['issue.created', 'issue.updated', 'issue.deleted', 'comment.created', '*'];
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>Webhooks</h4>
      <p class="muted">Each delivery is a POST with JSON <code>{event, data, createdAt}</code> signed with HMAC-SHA256 in <code>x-itsaplan-signature</code> and named in <code>x-itsaplan-event</code>. Failed deliveries retry with backoff.</p>
      <div class="stack compact">
        ${webhooks.length
          ? webhooks.map((w) => `<div class="stack compact" style="border:1px solid var(--border);border-radius:10px;padding:10px">
              <div class="row spread">
                <span><strong>${esc(w.name || w.url)}</strong> ${w.name ? `<span class="muted">· ${esc(w.url)}</span>` : ''}</span>
                <span class="row auto"><span class="tag ${w.enabled ? 'ok' : ''}">${w.enabled ? 'enabled' : 'paused'}</span></span>
              </div>
              <div class="muted" style="font-size:12px">Events: ${esc((w.events || []).join(', '))}</div>
              <div class="row auto" style="flex-wrap:wrap">
                <button type="button" data-webhook-test="${w.id}">Send test</button>
                <button type="button" data-webhook-toggle="${w.id}" data-enabled="${w.enabled ? '1' : '0'}">${w.enabled ? 'Pause' : 'Enable'}</button>
                <button type="button" data-webhook-deliveries="${w.id}">Deliveries</button>
                <button type="button" class="danger" data-webhook-delete="${w.id}">Delete</button>
              </div>
              <div class="stack compact hidden" id="webhook-deliveries-${w.id}"></div>
            </div>`).join('')
          : '<div class="empty-state">No webhooks yet.</div>'}
      </div>
    </div>
    <div class="section">
      <h4>Add webhook</h4>
      <form id="webhook-add" class="stack compact">
        <div class="row">
          <input name="name" placeholder="Name (optional)" maxlength="120" />
          <input name="url" placeholder="https://example.com/hook" required maxlength="500" />
        </div>
        <div class="row" style="flex-wrap:wrap">
          ${events.map((e) => `<label class="inline"><input type="checkbox" name="event" value="${e}" ${['issue.created', 'issue.updated', 'comment.created'].includes(e) ? 'checked' : ''} /> <span>${esc(e)}</span></label>`).join('')}
        </div>
        <div class="row"><button type="submit" class="primary">Add webhook</button></div>
      </form>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('webhook-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = event.target;
    const data = new FormData(form);
    const selected = Array.from(form.querySelectorAll('input[name="event"]:checked')).map((el) => el.value);
    try {
      const created = await api(`/projects/${pathKey}/webhooks`, {
        method: 'POST',
        json: { name: String(data.get('name') || ''), url: String(data.get('url') || ''), events: selected },
      });
      if (created && created.secret) {
        window.prompt('Copy the signing secret now. It is not shown again.', created.secret);
      }
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('settings-content').querySelectorAll('button[data-webhook-test]').forEach((b) => b.addEventListener('click', async () => {
    try {
      const result = await api(`/webhooks/${b.dataset.webhookTest}/test`, { method: 'POST', json: {} });
      toast(result.status === 'delivered' ? `Delivered (HTTP ${result.responseCode})` : `Delivery failed${result.responseCode ? ` (HTTP ${result.responseCode})` : ''}`);
    } catch (error) { toast(error.message); }
  }));
  $('settings-content').querySelectorAll('button[data-webhook-toggle]').forEach((b) => b.addEventListener('click', async () => {
    try {
      await api(`/webhooks/${b.dataset.webhookToggle}`, { method: 'PATCH', json: { enabled: b.dataset.enabled !== '1' } });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
  $('settings-content').querySelectorAll('button[data-webhook-deliveries]').forEach((b) => b.addEventListener('click', async () => {
    const box = $('webhook-deliveries-' + b.dataset.webhookDeliveries);
    if (!box) return;
    box.classList.toggle('hidden');
    if (box.classList.contains('hidden')) return;
    box.innerHTML = '<p class="muted">Loading...</p>';
    try {
      const deliveries = (await api(`/projects/${pathKey}/webhooks/${b.dataset.webhookDeliveries}/deliveries`)) || [];
      box.innerHTML = deliveries.length
        ? deliveries.map((d) => `<div class="asset-row" style="font-size:12px"><span>${esc(d.event)} · ${esc(d.status)}${d.responseCode ? ` · HTTP ${d.responseCode}` : ''}${d.error ? ` · ${esc(d.error)}` : ''}</span><span class="muted">${esc(formatDate(d.createdAt))}</span></div>`).join('')
        : '<p class="muted">No deliveries yet.</p>';
    } catch (error) { box.innerHTML = `<p class="error">${esc(error.message)}</p>`; }
  }));
  $('settings-content').querySelectorAll('button[data-webhook-delete]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Delete this webhook?')) return;
    try {
      await api(`/webhooks/${b.dataset.webhookDelete}`, { method: 'DELETE' });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
}

async function settingsAutoArchive(pathKey) {
  const archive = (await api(`/projects/${pathKey}/settings/auto-archive`)) || {};
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>Auto-archive</h4>
      <p class="muted">Automatically archive issues after they stay in a final state. Leave a field empty to turn it off for that state.</p>
      <form id="archive-form" class="stack compact">
        <label>Completed after (days) <input name="completedDays" type="number" min="1" max="3650" value="${archive.completedDays ?? ''}" /></label>
        <label>Canceled after (days) <input name="canceledDays" type="number" min="1" max="3650" value="${archive.canceledDays ?? ''}" /></label>
        <div class="row"><button type="submit" class="primary">Save auto-archive</button></div>
      </form>
    </div>`;
  $('archive-form').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    const num = (v) => (String(v || '').trim() ? Number(v) : null);
    try {
      await api(`/projects/${pathKey}/settings/auto-archive`, { method: 'PATCH', json: { completedDays: num(form.get('completedDays')), canceledDays: num(form.get('canceledDays')) } });
      toast('Auto-archive saved');
    } catch (error) { toast(error.message); }
  });
}

async function settingsMembers(pathKey) {
  const members = (await api(`/projects/${pathKey}/members`)) || [];
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>Project members</h4>
      <div class="stack compact">
        ${members.length
          ? members.map((m) => `<div class="asset-row"><span>${esc(m.name)} <span class="muted">(${esc(m.email)})</span>${m.roleName ? ` · ${esc(m.roleName)}` : ''}</span><span class="row auto"><select data-project-member-role="${esc(m.userId)}" style="width:auto">${['owner', 'member'].map((r) => `<option value="${r}" ${m.role === r ? 'selected' : ''}>${r}</option>`).join('')}</select><button type="button" class="danger" data-del-project-member="${esc(m.userId)}">Remove</button></span></div>`).join('')
          : '<div class="empty-state">No members yet.</div>'}
      </div>
      <form id="project-member-add" class="row">
        <input name="email" type="email" placeholder="Member email" required />
        <select name="role"><option value="member">member</option><option value="owner">owner</option></select>
        <button type="submit" class="primary">Add member</button>
      </form>
    </div>
    <div class="section">
      <h4>Invite by email</h4>
      <p class="muted">Send a project invite. If email delivery is off, copy the invite link and share it directly.</p>
      <form id="invite-add" class="row">
        <input name="email" type="email" placeholder="Invitee email" required />
        <select name="role"><option value="member">member</option><option value="owner">owner</option></select>
        <button type="submit" class="primary">Create invite</button>
      </form>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('project-member-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/members`, { method: 'POST', json: { email: String(form.get('email') || ''), role: String(form.get('role') || 'member') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('invite-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      const invite = await api(`/projects/${pathKey}/invites`, { method: 'POST', json: { email: String(form.get('email') || ''), role: String(form.get('role') || 'member') } });
      const url = window.location.origin + invite.acceptUrl;
      window.prompt('Invite link. Copy it and send it to the invitee.', url);
    } catch (error) { toast(error.message); }
  });
  $('settings-content').querySelectorAll('select[data-project-member-role]').forEach((sel) => sel.addEventListener('change', async () => {
    try {
      await api(`/projects/${pathKey}/members/${encodeURIComponent(sel.dataset.projectMemberRole)}`, { method: 'PATCH', json: { role: sel.value } });
      toast('Role updated');
    } catch (error) { toast(error.message); }
  }));
  $('settings-content').querySelectorAll('button[data-del-project-member]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Remove this member?')) return;
    try {
      await api(`/projects/${pathKey}/members/${encodeURIComponent(b.dataset.delProjectMember)}`, { method: 'DELETE' });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
}

async function settingsGit(pathKey, teamId) {
  const repos = (await api(`/projects/${pathKey}/repositories`).catch(() => [])) || [];
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>Repositories for this project</h4>
      <p class="muted">Link repositories to sync pull requests and link them to issues.</p>
      <div class="stack compact">
        ${repos.length
          ? repos.map((r) => `<div class="asset-row"><span>${esc(r.repository)}</span><span class="row auto"><button type="button" data-repo-sync="${r.id}">Sync PRs</button><button type="button" class="danger" data-repo-delete="${r.id}">Disconnect</button></span></div>`).join('')
          : '<div class="empty-state">No repositories connected.</div>'}
      </div>
      <form id="repo-add" class="row">
        <input name="repository" placeholder="owner/name" required />
        <button type="submit" class="primary">Connect repository</button>
      </form>
      <div class="row auto"><button type="button" id="open-git-connections">Manage team Git connections</button></div>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('repo-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/repositories`, { method: 'POST', json: { repository: String(form.get('repository') || '') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('open-git-connections').addEventListener('click', () => {
    state.manageTeamId = teamId;
    renderManage('git');
  });
  $('settings-content').querySelectorAll('button[data-repo-sync]').forEach((b) => b.addEventListener('click', async () => {
    try {
      const result = await api(`/projects/${pathKey}/repositories/${b.dataset.repoSync}/sync`, { method: 'POST', json: {} });
      toast(`Synced ${result.pulls} PRs, linked ${result.linked}`);
    } catch (error) { toast(error.message); }
  }));
  $('settings-content').querySelectorAll('button[data-repo-delete]').forEach((b) => b.addEventListener('click', async () => {
    if (!window.confirm('Disconnect this repository?')) return;
    try {
      await api(`/projects/${pathKey}/repositories/${b.dataset.repoDelete}`, { method: 'DELETE' });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
}

async function settingsImportExport(pathKey) {
  const jobs = (await api(`/projects/${pathKey}/import-jobs`).catch(() => [])) || [];
  $('settings-content').innerHTML = `
    <div class="section">
      <h4>Import</h4>
      <p class="muted">Create an import job from Plane, Linear or Trello. Jobs keep their status and can be paused, resumed or canceled.</p>
      <div class="stack compact">
        ${jobs.length
          ? jobs.map((j) => `<div class="asset-row"><span><strong>${esc(j.source)}</strong> import #${j.id} <span class="muted">· ${esc(j.status)}</span></span><span class="row auto">${j.status === 'pending' ? `<button type="button" data-import-status="${j.id}" data-status="running">Resume</button>` : ''}${j.status === 'running' ? `<button type="button" data-import-status="${j.id}" data-status="paused">Pause</button>` : ''}<button type="button" class="danger" data-import-status="${j.id}" data-status="canceled">Cancel</button></span></div>`).join('')
          : '<div class="empty-state">No import jobs yet.</div>'}
      </div>
      <form id="import-add" class="row">
        <select name="source"><option value="plane">Plane</option><option value="linear">Linear</option><option value="trello">Trello</option></select>
        <button type="submit" class="primary">Create import job</button>
      </form>
    </div>
    <div class="section">
      <h4>Export</h4>
      <p class="muted">Download this project as JSON, including issues, comments and structure.</p>
      <div class="row auto"><a class="button" href="/projects/${pathKey}/import-jobs/export" target="_blank" rel="noopener">Download project JSON</a></div>
    </div>`;
  const refresh = () => renderProjectSettings().catch((error) => toast(error.message));
  $('import-add').addEventListener('submit', async (event) => {
    event.preventDefault();
    const form = new FormData(event.target);
    try {
      await api(`/projects/${pathKey}/import-jobs`, { method: 'POST', json: { source: String(form.get('source') || 'plane') } });
      await refresh();
    } catch (error) { toast(error.message); }
  });
  $('settings-content').querySelectorAll('button[data-import-status]').forEach((b) => b.addEventListener('click', async () => {
    try {
      const action = b.dataset.status === 'running' ? 'resume' : b.dataset.status === 'paused' ? 'pause' : 'cancel';
      await api(`/import-jobs/${b.dataset.importStatus}/${action}`, { method: 'POST', json: {} });
      await refresh();
    } catch (error) { toast(error.message); }
  }));
}

async function renderProjectSettings() {
  const project = state.current.project;
  const pathKey = encodeURIComponent(project.pathKey);
  const section = state.settingsSection || 'general';
  $('panel').innerHTML = `
    <div class="page">
      <div class="page-head">
        <div>
          <h3>Settings</h3>
          <p class="muted">Project settings for ${esc(project.name)}.</p>
        </div>
      </div>
      <div class="settings-layout">
        <nav class="settings-nav">
          ${SETTINGS_SECTIONS.map(([key, label]) => `<button type="button" class="${key === section ? 'active' : ''}" data-settings-section="${key}">${esc(label)}</button>`).join('')}
        </nav>
        <div class="settings-content" id="settings-content"><p class="muted">Loading...</p></div>
      </div>
    </div>`;
  $('panel').querySelectorAll('button[data-settings-section]').forEach((b) => b.addEventListener('click', () => {
    state.settingsSection = b.dataset.settingsSection;
    renderProjectSettings().catch((error) => toast(error.message));
  }));
  if (section === 'general') await settingsGeneral(pathKey, project);
  else if (section === 'states') await settingsStates(pathKey);
  else if (section === 'labels') await settingsLabels(pathKey);
  else if (section === 'issue-types') await settingsIssueTypes(pathKey);
  else if (section === 'custom-fields') await settingsCustomFields(pathKey);
  else if (section === 'templates') await settingsTemplates(pathKey);
  else if (section === 'integrations') await settingsIntegrations(project.teamId);
  else if (section === 'webhooks') await settingsWebhooks(pathKey);
  else if (section === 'auto-archive') await settingsAutoArchive(pathKey);
  else if (section === 'members') await settingsMembers(pathKey);
  else if (section === 'git') await settingsGit(pathKey, project.teamId);
  else if (section === 'import-export') await settingsImportExport(pathKey);
}

// --- Public pages (share links and invites) --------------------------------

async function renderSharePage(token) {
  $('app-view').classList.add('hidden');
  $('auth-view').classList.add('hidden');
  const view = $('public-view');
  view.classList.remove('hidden');
  view.innerHTML = `<div class="public-shell"><div class="public-top"><div class="public-brand"><span class="logo">◆</span> It's a Plan</div></div><div class="public-card"><p class="muted">Loading shared issue...</p></div></div>`;
  try {
    const issue = await api(`/share/issue/${encodeURIComponent(token)}`);
    document.title = `${issue.identifier} · ${issue.title}`;
    const comments = (issue.comments || [])
      .map((comment) => `<div class="comment"><div class="comment-meta">${esc(comment.authorName || 'Member')} · ${esc(formatDate(comment.createdAt))}</div><p>${esc(comment.body)}</p></div>`)
      .join('');
    view.innerHTML = `
      <div class="public-shell">
        <div class="public-top">
          <div class="public-brand"><span class="logo">◆</span> It's a Plan</div>
          <span class="tag">Shared issue</span>
        </div>
        <article class="public-card">
          <div class="public-meta">
            <span class="issue-id">${esc(issue.identifier)}</span>
            ${issue.priority && issue.priority !== 'none' ? `<span class="pill ${esc(issue.priority)}">${esc(issue.priority)}</span>` : ''}
            <span class="tag">${esc(issue.projectName || '')}</span>
            ${issue.columnName ? `<span class="tag">${esc(issue.columnName)}</span>` : ''}
          </div>
          <h1>${esc(issue.title)}</h1>
          ${issue.description ? `<p class="public-description">${esc(issue.description)}</p>` : '<p class="muted">No description.</p>'}
          ${comments ? `<div class="stack"><h4 style="margin:0;font-size:13px;color:var(--muted-foreground)">Comments</h4>${comments}</div>` : ''}
        </article>
        <p class="muted" style="text-align:center;font-size:12px">Shared from It's a Plan.</p>
      </div>`;
  } catch (error) {
    view.innerHTML = `
      <div class="public-shell">
        <div class="public-top"><div class="public-brand"><span class="logo">◆</span> It's a Plan</div></div>
        <div class="public-card"><h1>Link not available</h1><p class="muted">${esc(error.message)}. The link may have expired or been revoked.</p></div>
      </div>`;
  }
}

async function renderInvitePage(token) {
  $('app-view').classList.add('hidden');
  $('auth-view').classList.add('hidden');
  const view = $('public-view');
  view.classList.remove('hidden');
  view.innerHTML = `<div class="public-shell"><div class="public-top"><div class="public-brand"><span class="logo">◆</span> It's a Plan</div></div><div class="public-card invite-hero"><p class="muted">Loading invite...</p></div></div>`;
  let invite;
  try {
    invite = await api(`/invites/${encodeURIComponent(token)}`);
  } catch (error) {
    view.innerHTML = `
      <div class="public-shell">
        <div class="public-top"><div class="public-brand"><span class="logo">◆</span> It's a Plan</div></div>
        <div class="public-card invite-hero"><h1>Invite not found</h1><p class="muted">${esc(error.message)}</p></div>
      </div>`;
    return;
  }
  let me = null;
  try {
    me = await api('/me');
  } catch (_) {
    me = null;
  }
  const shellHead = `<div class="public-shell"><div class="public-top"><div class="public-brand"><span class="logo">◆</span> It's a Plan</div></div>`;
  const renderStatus = (body) => {
    view.innerHTML = `${shellHead}<div class="public-card invite-hero"><span class="logo">◆</span>${body}</div></div>`;
  };
  if (invite.status !== 'pending') {
    renderStatus(`<h1>Invite ${esc(invite.status)}</h1><p class="muted">This invite is no longer pending.</p>`);
    return;
  }
  document.title = `Join ${invite.projectName} · It's a Plan`;
  const signedIn = Boolean(me);
  renderStatus(`
    <h1>Join ${esc(invite.projectName)}</h1>
    <p class="muted">${esc(invite.workspaceName)} · project <code>${esc(invite.projectKey)}</code> · role <strong>${esc(invite.role)}</strong></p>
    <p class="muted">${signedIn ? `Signed in as ${esc(me.email)}.` : `This invite is for ${esc(invite.email)}. Sign in with that account to accept it.`}</p>
    <div class="invite-actions">
      ${signedIn
        ? `<button type="button" class="primary" id="invite-accept">Accept invite</button>`
        : `<button type="button" class="primary" id="invite-signin">Sign in to accept</button>`}
      <button type="button" id="invite-reject">Decline</button>
    </div>`);
  if ($('invite-signin')) $('invite-signin').addEventListener('click', () => {
    state.pendingPath = window.location.pathname;
    $('public-view').classList.add('hidden');
    showAuth();
  });
  if ($('invite-accept')) $('invite-accept').addEventListener('click', async () => {
    try {
      const result = await api(`/invites/${encodeURIComponent(token)}/accept`, { method: 'POST', json: {} });
      window.location.href = '/';
      return result;
    } catch (error) {
      toast(error.message);
    }
  });
  $('invite-reject').addEventListener('click', async () => {
    if (!window.confirm('Decline this invite?')) return;
    try {
      await api(`/invites/${encodeURIComponent(token)}/reject`, { method: 'POST', json: {} });
      renderStatus('<h1>Invite declined</h1><p class="muted">You can close this page.</p>');
    } catch (error) { toast(error.message); }
  });
}

// --- Start -----------------------------------------------------------------

(async function start() {
  const path = window.location.pathname;
  if (path.startsWith('/s/')) {
    await renderSharePage(decodeURIComponent(path.slice(3)));
    return;
  }
  if (path.startsWith('/invite/')) {
    await renderInvitePage(decodeURIComponent(path.slice(8)));
    return;
  }
  const themeBtn = $('theme-toggle');
  if (themeBtn) themeBtn.addEventListener('click', () => {
    const next = document.documentElement.classList.contains('dark') ? 'light' : 'dark';
    setTheme(next);
  });
  const config = await api('/auth-config').catch(() => null);
  if (config && config.hasUsers === false) {
    setAuthTab('signup');
  } else {
    setAuthTab('signin');
  }
  renderOAuthButtons(config);
  const params = new URLSearchParams(window.location.search);
  if (window.location.pathname === '/magic-link' && params.get('token')) {
    try {
      await api(`/api/auth/magic-link/verify?token=${encodeURIComponent(params.get('token'))}`);
      window.history.replaceState({}, '', '/');
    } catch (error) {
      authError(error);
    }
  }
  await boot();
})();
