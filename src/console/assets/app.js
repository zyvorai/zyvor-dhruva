// Copyright 2026 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0
'use strict';

// Everything from the server is shown with textContent, never as HTML.
const view = document.getElementById('view');
let turn = 0;

function el(tag, attrs, ...children) {
  const node = document.createElement(tag);
  for (const [name, value] of Object.entries(attrs || {})) node.setAttribute(name, value);
  for (const child of children.flat()) {
    if (child !== null && child !== undefined && child !== false) node.append(child);
  }
  return node;
}
const pill = (text, tone) => el('span', { class: `pill ${tone || ''}` }, text);
const short = (commit) => (commit ? commit.slice(0, 12) : 'none');
const when = (seconds) => (seconds ? new Date(seconds * 1000).toLocaleString() : 'time not recorded');
const card = (items, empty) =>
  el('div', { class: 'card list' }, items.length ? items : el('div', { class: 'item sub' }, empty));
const item = (title, detail, tags) =>
  el('div', { class: 'item' }, el('div', { class: 'row' }, tags, el('code', {}, title)),
    detail ? el('div', { class: 'sub' }, detail) : null);

function token() {
  try { return sessionStorage.getItem('token'); } catch (e) { return null; }
}

async function get(path) {
  const headers = token() ? { Authorization: `Bearer ${token()}` } : {};
  const response = await fetch(path, { headers, cache: 'no-store' });
  const body = await response.json();
  if (!response.ok) throw Object.assign(new Error(body.error), { status: response.status });
  return body;
}

function signIn(message) {
  const input = el('input', { type: 'password', autocomplete: 'off', placeholder: 'Access token', 'aria-label': 'Access token' });
  const form = el('form', {}, el('h1', {}, 'Sign in'), el('p', { class: 'sub' }, message), input,
    el('button', { class: 'primary', type: 'submit' }, 'Continue'));
  form.addEventListener('submit', (event) => {
    event.preventDefault();
    try { sessionStorage.setItem('token', input.value.trim()); } catch (e) { /* kept for nothing */ }
    render();
  });
  view.replaceChildren(form);
  input.focus();
}

function health(app) {
  if (app.error) return pill('unreadable', 'bad');
  if (!app.applied) return pill('not deployed', '');
  if (app.unwell) return pill(`${app.unwell} failed`, 'bad');
  if (app.differing) return pill(`${app.differing} differ`, 'warn');
  return pill('in sync', 'good');
}

async function apps() {
  const { apps: list } = await get('/api/apps');
  return [el('h1', {}, 'Applications'), el('p', { class: 'sub' }, 'What is applied, and whether the cluster still matches it.'),
    el('div', { class: 'grid' }, list.map((app) =>
      el('a', { class: 'card', href: `#/${app.name}` }, el('h3', {}, app.name),
        el('div', { class: 'row' }, health(app), app.locked ? pill('locked', 'warn') : null,
          app.latest ? pill(`last run ${app.latest}`) : null),
        el('p', { class: 'sub' }, app.error || `commit ${short(app.applied)} · ${app.total} objects`))))];
}

async function overview(name) {
  const app = await get(`/api/apps/${name}`);
  const stat = (label, value) => el('div', { class: 'card' }, el('span', { class: 'sub' }, label), el('b', {}, String(value)));
  return [el('div', { class: 'stats' }, stat('Commit', short(app.applied)), stat('Objects', app.total),
    stat('Differ', app.differing), stat('Failed', app.unwell)),
  el('h2', {}, 'Objects'),
  card(app.objects.map((o) => item(o.object, o.paths.join(', '), [
    pill(o.state, o.state === 'in sync' ? 'good' : 'warn'),
    o.health ? pill(o.health, o.health === 'failed' ? 'bad' : o.health === 'healthy' ? 'good' : 'warn') : null])),
  'Nothing is tracked yet.'),
  el('h2', {}, 'History'),
  card(app.history.map((run) => item(short(run.commit), when(run.finished || run.started),
    pill(run.status, run.status === 'failed' ? 'bad' : 'good'))), 'No deployment is recorded.')];
}

async function plan(name) {
  const p = await get(`/api/apps/${name}/plan`);
  const changes = p.apply.filter((a) => a.action !== 'unchanged' || a.ownedElsewhere);
  return [el('p', { class: 'sub' }, `What applying commit ${short(p.commit)} would do. Nothing is approved here, and values are not shown.`),
    el('h2', {}, 'Risks'),
    card(p.risks.map((r) => item(r.object, r.reason, pill(r.kind, 'bad'))), 'No risk was found. That is not proof the change is safe.'),
    el('h2', {}, 'Changes'),
    card([
      changes.map((a) => item(a.object, [a.paths.join(', '), a.restartNeeded ? 'needs a restart' : '',
        a.ownedElsewhere ? 'belongs to another application' : ''].filter(Boolean).join(' · '),
      pill(a.action, a.action === 'create' ? 'good' : 'warn'))),
      p.delete.map((d) => item(d.object, '', pill('delete', 'bad'))),
      p.keep.map((k) => item(k.object, k.reason, pill('keep'))),
    ].flat(), 'The cluster already matches this commit.')];
}

async function drift(name) {
  const report = await get(`/api/apps/${name}/drift`);
  const objects = report.objects.map((o) => [el('h2', {}, o.object),
    card([
      o.deleted ? item('the object', 'It was deleted outside Git.', pill('deleted', 'bad')) : null,
      o.fields.map((f) => item(f.path,
        [f.why, f.writers.map((w) => w.manager).join(', ')].filter(Boolean).join(' · '),
        pill(f.suggestion, 'warn'))),
      o.additions.map((a) => item(a.path, `added by ${a.writer.manager}; apply leaves it`, pill('added'))),
    ].flat().filter(Boolean), 'Nothing to show.')]);
  let intro = 'Nothing differs from what was deployed.';
  if (!report.compared) intro = 'There is no earlier deployment to compare with.';
  else if (report.objects.length) intro = 'Changed outside Git. A writer name is chosen by the client and is not an identity.';
  return [el('p', { class: 'sub' }, intro), objects];
}

async function explain(name) {
  const found = await get(`/api/apps/${name}/explain`);
  return [el('p', { class: 'sub' }, found.summary || 'Nothing is recorded.'),
    found.findings.map((f) => [el('h2', {}, f.object), card(f.facts.map((fact) => el('div', { class: 'item' }, fact)), 'No fact.')])];
}

const tabs = [['', 'Overview', overview], ['plan', 'Plan', plan], ['drift', 'Drift', drift], ['explain', 'Explain', explain]];

async function render() {
  const mine = ++turn;
  const [, name, tab = ''] = location.hash.split('/');
  const safe = name && /^[a-z0-9-]+$/.test(name) ? name : null;
  const chosen = tabs.find((t) => t[0] === tab) || tabs[0];
  const head = safe ? [el('h1', {}, safe), el('div', { class: 'tabs' }, tabs.map(([id, label]) => {
    const link = el('a', { href: `#/${safe}${id ? `/${id}` : ''}` }, label);
    if (id === chosen[0]) link.setAttribute('aria-current', 'page');
    return link;
  }))] : [];
  view.replaceChildren(...head, el('p', { class: 'sub' }, 'Reading…'));
  try {
    const body = safe ? await chosen[2](safe) : await apps();
    if (mine === turn) view.replaceChildren(...head, ...body.flat(3));
  } catch (error) {
    if (mine !== turn) return;
    if (error.status === 401) signIn(error.message);
    else view.replaceChildren(...head, el('p', { class: 'bad' }, error.message));
  }
}

const theme = document.getElementById('theme');
const modes = ['auto', 'light', 'dark'];
function setTheme(mode) {
  if (mode === 'auto') delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = mode;
  theme.textContent = mode[0].toUpperCase() + mode.slice(1);
  try { localStorage.setItem('theme', mode); } catch (e) { /* not kept */ }
}
let saved = 'auto';
try { saved = localStorage.getItem('theme') || 'auto'; } catch (e) { /* not kept */ }
setTheme(modes.includes(saved) ? saved : 'auto');
theme.addEventListener('click', () => setTheme(modes[(modes.indexOf(theme.textContent.toLowerCase()) + 1) % 3]));
document.getElementById('refresh').addEventListener('click', render);
window.addEventListener('hashchange', render);
render();
