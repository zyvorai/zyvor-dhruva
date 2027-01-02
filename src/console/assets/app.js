// Copyright 2027 Zyvor AI Labs · https://zyvor.dev
// SPDX-License-Identifier: LicenseRef-Zyvor-Production-2.0
'use strict';

// Everything from the server is shown with textContent, never as HTML.
const view = document.getElementById('view');
let turn = 0;

// Original line icons on a 24-unit grid, drawn with the current colour.
const ICONS = {
  star: 'M12 2l2.2 7.8L22 12l-7.8 2.2L12 22l-2.2-7.8L2 12l7.8-2.2z',
  app: 'M12 2.8l8 4.6v9.2l-8 4.6-8-4.6V7.4zM4.2 7.5L12 12l7.8-4.5M12 12v9',
  commit: 'M12 8.5a3.5 3.5 0 100 7 3.5 3.5 0 000-7zM2 12h6.5M15.5 12H22',
  layers: 'M12 3l9 5-9 5-9-5zM3 12.5l9 5 9-5M3 16.5l9 5 9-5',
  diff: 'M7 4v12M4 7h6M14 17h6M8 20h.01M17 4l-9 16',
  alert: 'M12 3.5L22 20H2zM12 10v4.5M12 17.4v.1',
  check: 'M4.5 12.5l4.8 4.8L19.5 7',
  clock: 'M12 3a9 9 0 100 18 9 9 0 000-18zM12 7.5V12l3.2 2',
  plus: 'M12 5v14M5 12h14',
  edit: 'M4 20l4.2-1 10.5-10.5a2.3 2.3 0 00-3.2-3.2L5 15.8zM13.8 7l3.2 3.2',
  trash: 'M4 7h16M9 7V4h6v3M6.5 7l1 13h9l1-13M10 11v5M14 11v5',
  shield: 'M12 3l8 3v5.5c0 4.8-3.2 8-8 9.5-4.8-1.5-8-4.700-8-9.5V6zM8.5 12l2.5 2.5 4.5-4.5',
  lock: 'M6 11h12v9H6zM8.5 11V8a3.5 3.5 0 017 0v3M12 14.5v2',
  key: 'M8 10a5 5 0 100 10 5 5 0 000-10zM11.5 11.5L20 3M16 7l3 3M14 9l2.5 2.5',
  eye: 'M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.500 12 18.500 2.500 12 2.500 12zM12 9a3 3 0 100 6 3 3 0 000-6z',
  grid: 'M4 4h6.5v6.5H4zM13.5 4H20v6.5h-6.5zM4 13.5h6.500V20H4zM13.500 13.500H20V20h-6.500z',
  chat: 'M4 5h16v11H10l-5 4v-4H4zM8.5 10.5h7',
  wave: 'M2 12c2.500-6 5-6 7.500 0s5 6 7.500 0c1.700-4 3.300-5 5-3',
  refresh: 'M20 11a8 8 0 00-14.5-4.5L4 8M4 4v4h4M4 13a8 8 0 0014.5 4.5L20 16M20 20v-4h-4',
  sun: 'M12 8a4 4 0 100 8 4 4 0 000-8zM12 2v2.500M12 19.500V22M2 12h2.500M19.500 12H22M4.900 4.900l1.800 1.800M17.300 17.300l1.800 1.800M19.100 4.900l-1.800 1.800M6.700 17.300l-1.800 1.800',
  moon: 'M19.5 14.5A8.5 8.5 0 119.5 4.5a7 7 0 0010 10z',
  auto: 'M12 3a9 9 0 100 18 9 9 0 000-18zM12 3v18M12 7h5.500M12 12h9M12 17h5.500',
  out: 'M14 4H5v16h9M10 12h11M17.5 8.5L21 12l-3.5 3.5',
};
const SVG = 'http://www.w3.org/2000/svg';
function svg(tag, attrs, ...children) {
  const node = document.createElementNS(SVG, tag);
  for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value);
  node.append(...children);
  return node;
}
const icon = (name, extra) =>
  svg('svg', { viewBox: '0 0 24 24', class: `icon ${extra || ''}`, 'aria-hidden': 'true' }, svg('path', { d: ICONS[name] }));
const tile = (name, tone) => el('span', { class: `tile ${tone || 'blue'}` }, icon(name));

// The pole star with the sky turning round it.
function sky() {
  const colours = ['c1', 'c2', 'c3'];
  const orbits = [46, 68, 90].map((r, i) => svg('g', { class: `orbit o${i + 1}` },
    svg('circle', { cx: 100, cy: 100, r, class: 'ring' }),
    svg('path', { d: `M${100 + r} 100A${r} ${r} 0 0 1 ${100 - r / 2} ${100 + r * 0.866}`, class: `arc ${colours[i]}` }),
    svg('circle', { cx: 100 - r / 2, cy: 100 + r * 0.866, r: 4, class: `dot ${colours[i]}` })));
  return svg('svg', { viewBox: '0 0 200 200', class: 'sky', 'aria-hidden': 'true' }, ...orbits,
    svg('path', { class: 'polestar', d: 'M100 72l5.500 22.500L128 100l-22.500 5.500L100 128l-5.500-22.500L72 100l22.500-5.500z' }));
}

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
const quiet = (text, name) => el('div', { class: 'empty' }, tile(name || 'check', 'green'), el('p', { class: 'sub' }, text));
const card = (items, empty) => el('div', { class: 'card list' }, items.length ? items : quiet(empty));
const item = (title, detail, tags, name, tone) =>
  el('div', { class: 'item' }, tile(name || 'layers', tone),
    el('div', { class: 'body' }, el('div', { class: 'row' }, tags, el('code', {}, title)),
      detail ? el('div', { class: 'sub' }, detail) : null));
const heading = (text, name) => el('h2', {}, icon(name), text);

function token() {
  try { return sessionStorage.getItem('token'); } catch (e) { return null; }
}

async function get(path, send) {
  const headers = token() ? { Authorization: `Bearer ${token()}` } : {};
  const options = { headers, cache: 'no-store' };
  if (send) {
    headers['Content-Type'] = 'application/json';
    Object.assign(options, { method: 'POST', body: JSON.stringify(send) });
  }
  const response = await fetch(path, options);
  const body = await response.json();
  if (!response.ok) throw Object.assign(new Error(body.error), { status: response.status });
  return body;
}

function signIn(message) {
  document.body.classList.add('signed-out');
  const input = el('input', { type: 'password', autocomplete: 'off', placeholder: 'Paste your access token', 'aria-label': 'Access token' });
  const reveal = el('button', { type: 'button', class: 'ghost', 'aria-label': 'Show or hide the token' }, icon('eye'));
  reveal.addEventListener('click', () => { input.type = input.type === 'password' ? 'text' : 'password'; });
  const command = (text) => el('pre', {}, el('code', {}, text));
  const help = el('details', {},
    el('summary', {}, 'Where do I get the token?'),
    el('p', {}, 'There are no user names or passwords. The access token is the content of the file that whoever runs this console passed as ',
      el('code', {}, '--token-file'), '.'),
    el('p', {}, 'If you run it, print the token on the console’s machine:'),
    command('cat /path/to/token'),
    el('p', {}, 'To make one, or replace it, then restart the console:'),
    command('openssl rand -hex 32 > token\nchmod 600 token'),
    el('p', {}, 'If someone else runs it, ask them for it. The token is kept only in this browser tab.'));
  const form = el('form', { class: 'signin' }, sky(),
    el('h1', {}, 'Dhruva Console'),
    el('p', { class: 'lead' }, 'See what is applied, and whether your cluster still matches it.'),
    el('p', { class: `note ${token() ? 'bad' : 'sub'}`, role: 'status' }, token() ? 'That token was not accepted.' : message),
    el('div', { class: `field ${token() ? 'shake' : ''}` }, icon('key'), input, reveal),
    el('button', { class: 'primary', type: 'submit' }, 'Sign in'),
    el('div', { class: 'features' },
      [['shield', 'Approvers approve'], ['diff', 'Plan and drift'], ['lock', 'No Secrets shown']].map(([name, text]) =>
        el('span', {}, icon(name), text))),
    help);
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

// A ring that fills to the share of objects in sync.
function ring(good, total) {
  const share = total ? Math.round((100 * good) / total) : 0;
  return svg('svg', { viewBox: '0 0 44 44', class: 'gauge', role: 'img', 'aria-label': `${good} of ${total} in sync` },
    svg('circle', { cx: 22, cy: 22, r: 18, class: 'track' }),
    svg('circle', { cx: 22, cy: 22, r: 18, pathLength: 100, class: `fill ${share === 100 ? 'good' : 'warn'}`, 'stroke-dasharray': `${share} 100` }),
    svg('text', { x: 22, y: 26 }, `${share}%`));
}

async function apps() {
  const { apps: list } = await get('/api/apps');
  return [el('h1', {}, 'Applications'), el('p', { class: 'lead' }, 'What is applied, and whether the cluster still matches it.'),
    el('div', { class: 'grid' }, list.map((app) =>
      el('a', { class: 'card app', href: `#/${app.name}` },
        el('div', { class: 'head' }, tile('app', app.error || app.unwell ? 'red' : app.differing ? 'amber' : 'blue'),
          el('h3', {}, app.name),
          app.applied && !app.error ? ring(Math.max(0, app.total - Math.max(app.differing, app.unwell)), app.total) : null),
        el('div', { class: 'row' }, health(app), app.locked ? pill('locked', 'warn') : null,
          app.latest ? pill(`last run ${app.latest}`) : null),
        el('p', { class: 'sub' }, app.error || `commit ${short(app.applied)} · ${app.total} objects`))))];
}

function stat(label, value, name, tone) {
  const number = el('b', {}, String(value));
  if (typeof value === 'number' && value > 0 && !matchMedia('(prefers-reduced-motion: reduce)').matches) {
    const began = performance.now();
    const step = (now) => {
      const part = Math.min(1, (now - began) / 700);
      number.textContent = String(Math.round(value * (1 - (1 - part) ** 3)));
      if (part < 1) requestAnimationFrame(step);
    };
    number.textContent = '0';
    requestAnimationFrame(step);
  }
  return el('div', { class: 'card stat' }, tile(name, tone), el('span', { class: 'sub' }, label), number);
}

async function overview(name) {
  const app = await get(`/api/apps/${name}`);
  return [el('div', { class: 'stats' }, stat('Commit', short(app.applied), 'commit', 'purple'),
    stat('Objects', app.total, 'layers', 'blue'),
    stat('Differ', app.differing, 'diff', app.differing ? 'amber' : 'green'),
    stat('Failed', app.unwell, 'alert', app.unwell ? 'red' : 'green')),
  heading('Objects', 'layers'),
  card(app.objects.map((o) => item(o.object, o.paths.join(', '), [
    pill(o.state, o.state === 'in sync' ? 'good' : 'warn'),
    o.health ? pill(o.health, o.health === 'failed' ? 'bad' : o.health === 'healthy' ? 'good' : 'warn') : null],
  'app', o.health === 'failed' ? 'red' : o.state === 'in sync' ? 'green' : 'amber')),
  'Nothing is tracked yet.'),
  heading('History', 'clock'),
  card(app.history.map((run) => item(short(run.commit), [when(run.finished || run.started),
    run.approvedBy ? `approved by ${run.approvedBy}` : ''].filter(Boolean).join(' · '),
    pill(run.status, run.status === 'failed' ? 'bad' : 'good'),
    run.status === 'failed' ? 'alert' : 'check', run.status === 'failed' ? 'red' : 'green')), 'No deployment is recorded.')];
}

// The risks and changes of a plan, as the server picked them.
function changesOf(p) {
  const changes = p.apply.filter((a) => a.action !== 'unchanged' || a.ownedElsewhere);
  return [heading('Risks', 'shield'),
    card(p.risks.map((r) => item(r.object, r.reason, pill(r.kind, 'bad'), 'alert', 'red')), 'No risk was found. That is not proof the change is safe.'),
    heading('Changes', 'diff'),
    card([
      changes.map((a) => item(a.object, [a.paths.join(', '), a.restartNeeded ? 'needs a restart' : '',
        a.ownedElsewhere ? 'belongs to another application' : ''].filter(Boolean).join(' · '),
      pill(a.action, a.action === 'create' ? 'good' : 'warn'),
      a.action === 'create' ? 'plus' : 'edit', a.action === 'create' ? 'green' : 'amber')),
      p.delete.map((d) => item(d.object, '', pill('delete', 'bad'), 'trash', 'red')),
      p.keep.map((k) => item(k.object, k.reason, pill('keep'), 'lock', 'purple')),
    ].flat(), 'The cluster already matches this commit.')];
}

async function plan(name) {
  const p = await get(`/api/apps/${name}/plan`);
  return [el('p', { class: 'lead' }, `What applying commit ${short(p.commit)} would do now. Nothing is approved on this tab, and values are not shown.`),
    changesOf(p)];
}

// A token typed here replaces the one this tab holds.
function approverSignIn() {
  const input = el('input', { type: 'password', autocomplete: 'off', placeholder: 'Your approver token', 'aria-label': 'Approver token' });
  const form = el('form', { class: 'card approve' },
    el('p', {}, 'Only a named approver can approve. The view token cannot.'),
    el('div', { class: 'field' }, icon('key'), input),
    el('button', { class: 'primary', type: 'submit' }, 'Continue'));
  form.addEventListener('submit', (event) => {
    event.preventDefault();
    try { sessionStorage.setItem('token', input.value.trim()); } catch (e) { /* kept for nothing */ }
    render();
  });
  return form;
}

// Sends back the very commit and digest that are on the screen.
function approveForm(name, p) {
  const named = p.dataAtRisk.map((object) => {
    const input = el('input', { type: 'text', autocomplete: 'off', spellcheck: 'false', 'aria-label': `Type ${object}` });
    return { object, input, row: el('label', {}, 'Data is at risk. To accept, type ', el('code', {}, object), el('div', { class: 'field' }, input)) };
  });
  const status = el('p', { class: 'note', role: 'status' });
  const button = el('button', { class: 'primary', type: 'submit' }, `Approve commit ${short(p.commit)}`);
  const form = el('form', { class: 'card approve' },
    el('p', {}, `Signed in as ${p.you}. This approves exactly the plan above.`),
    el('p', { class: 'sub' }, 'commit ', el('code', {}, p.commit)),
    el('p', { class: 'sub' }, 'plan digest ', el('code', {}, p.digest)),
    named.map((n) => n.row), button, status);
  form.addEventListener('submit', async (event) => {
    event.preventDefault();
    button.disabled = true;
    try {
      await get(`/api/approvals/${name}`, {
        commit: p.commit,
        digest: p.digest,
        acceptDataLoss: named.filter((n) => n.input.value === n.object).map((n) => n.object),
      });
      status.textContent = 'Handed to the controller. Refresh to follow it.';
    } catch (error) {
      button.disabled = false;
      status.textContent = error.message;
    }
  });
  return form;
}

const PHASES = { pending: 'Waiting for approval', launching: 'Starting', running: 'Applying', succeeded: 'Applied',
  failed: 'The apply failed', unknown: 'How the last apply ended cannot be told', upToDate: 'Nothing to apply',
  blocked: 'Needs a person', error: 'The commit could not be planned' };

async function approve(name) {
  const p = await get(`/api/approvals/${name}`);
  if (!p.phase) return [el('p', { class: 'lead' }, 'The controller has not looked at this application yet.')];
  const lines = (list, tone) => card(list.map((text) =>
    el('div', { class: 'item' }, tile('alert', tone), el('div', { class: 'body' }, text))), 'None.');
  const out = [el('p', { class: 'lead' }, `${PHASES[p.phase] || p.phase}: commit ${short(p.commit)}.`),
    p.note ? el('p', { class: 'note bad' }, p.note) : null,
    p.attempt ? el('p', { class: 'sub' }, `Last run: commit ${short(p.attempt.commit)}, approved by ${p.attempt.by}, ${p.attempt.outcome || 'not over'}.`) : null];
  if (p.phase !== 'pending') return out;
  if (p.holds.length) out.push(heading('Why a person has to decide', 'shield'), lines(p.holds, 'amber'));
  if (p.plan) out.push(changesOf(p.plan));
  if (p.blockers.length) out.push(heading('Cannot be approved here', 'lock'), lines(p.blockers, 'red'));
  else out.push(p.digest ? approveForm(name, p) : approverSignIn());
  return out;
}

async function drift(name) {
  const report = await get(`/api/apps/${name}/drift`);
  const objects = report.objects.map((o) => [heading(o.object, 'app'),
    card([
      o.deleted ? item('the object', 'It was deleted outside Git.', pill('deleted', 'bad'), 'trash', 'red') : null,
      o.fields.map((f) => item(f.path,
        [f.why, f.writers.map((w) => w.manager).join(', ')].filter(Boolean).join(' · '),
        pill(f.suggestion, 'warn'), 'diff', 'amber')),
      o.additions.map((a) => item(a.path, `added by ${a.writer.manager}; apply leaves it`, pill('added'), 'plus', 'purple')),
    ].flat().filter(Boolean), 'Nothing to show.')]);
  let intro = 'Nothing differs from what was deployed.';
  if (!report.compared) intro = 'There is no earlier deployment to compare with.';
  else if (report.objects.length) intro = 'Changed outside Git. A writer name is chosen by the client and is not an identity.';
  return [el('p', { class: 'lead' }, intro),
    report.compared && !report.objects.length ? el('div', { class: 'card' }, quiet('In step with Git.')) : objects];
}

async function explain(name) {
  const found = await get(`/api/apps/${name}/explain`);
  return [el('p', { class: 'lead' }, found.summary || 'Nothing is recorded.'),
    found.findings.map((f) => [heading(f.object, 'chat'),
      card(f.facts.map((fact) => el('div', { class: 'item' }, tile('chat', 'purple'), el('div', { class: 'body' }, fact))), 'No fact.')])];
}

const tabs = [['', 'Overview', overview, 'grid'], ['plan', 'Plan', plan, 'diff'], ['drift', 'Drift', drift, 'wave'], ['explain', 'Explain', explain, 'chat']];

async function render() {
  const mine = ++turn;
  const [, name, tab = ''] = location.hash.split('/');
  const safe = name && /^[a-z0-9-]+$/.test(name) ? name : null;
  // Without approvers the server does not know this path.
  const approvals = await get('/api/approvals').then((a) => a.enabled, () => false);
  if (mine !== turn) return;
  document.getElementById('mode').textContent = approvals ? 'Approvals on' : 'Read only';
  const shown = approvals ? [...tabs, ['approve', 'Approve', approve, 'check']] : tabs;
  const chosen = shown.find((t) => t[0] === tab) || shown[0];
  const head = safe ? [el('h1', {}, safe), el('div', { class: 'tabs' }, shown.map(([id, label, , name]) => {
    const link = el('a', { href: `#/${safe}${id ? `/${id}` : ''}` }, icon(name), label);
    if (id === chosen[0]) link.setAttribute('aria-current', 'page');
    return link;
  }))] : [];
  view.replaceChildren(...head, el('div', { class: 'loading', role: 'status', 'aria-label': 'Reading' }, el('i'), el('i'), el('i')));
  try {
    const body = safe ? await chosen[2](safe) : await apps();
    if (mine !== turn) return;
    document.body.classList.remove('signed-out');
    document.getElementById('signout').hidden = !token();
    view.replaceChildren(...head, ...body.flat(3));
  } catch (error) {
    if (mine !== turn) return;
    if (error.status === 401) signIn(error.message);
    else view.replaceChildren(...head, el('p', { class: 'bad' }, error.message));
  }
}

const theme = document.getElementById('theme');
const modes = ['auto', 'light', 'dark'];
let mode = 'auto';
function setTheme(next) {
  mode = next;
  if (mode === 'auto') delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = mode;
  theme.replaceChildren(icon({ auto: 'auto', light: 'sun', dark: 'moon' }[mode], 'turn'));
  theme.setAttribute('aria-label', `Colour theme: ${mode}. Change`);
  theme.title = `Theme: ${mode}`;
  try { localStorage.setItem('theme', mode); } catch (e) { /* not kept */ }
}
let saved = 'auto';
try { saved = localStorage.getItem('theme') || 'auto'; } catch (e) { /* not kept */ }
setTheme(modes.includes(saved) ? saved : 'auto');
theme.addEventListener('click', () => setTheme(modes[(modes.indexOf(mode) + 1) % 3]));
const refresh = document.getElementById('refresh');
refresh.replaceChildren(icon('refresh'));
refresh.addEventListener('click', render);
const signout = document.getElementById('signout');
signout.replaceChildren(icon('out'));
signout.addEventListener('click', () => {
  try { sessionStorage.removeItem('token'); } catch (e) { /* not kept */ }
  signout.hidden = true;
  render();
});
document.getElementById('brand').prepend(icon('star', 'starmark'));
window.addEventListener('hashchange', render);
render();
