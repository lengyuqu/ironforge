#!/usr/bin/env node

import { readContractSource } from './contract-source.mjs';
import { readFileSync } from 'node:fs';
import path from 'node:path';

const root = process.cwd();
const backendPath = path.join(root, 'crates/rg-http/src/api/webhooks.rs');
const settingsLayoutPath = path.join(root, 'web/src/routes/[owner]/[repo]/settings/+layout.svelte');
const settingsPagePath = path.join(root, 'web/src/routes/[owner]/[repo]/settings/webhooks/+page.svelte');

const backend = readFileSync(backendPath, 'utf8');
const client = readFileSync('web/src/lib/api/webhooks.ts', 'utf8');
const settingsLayout = readFileSync(settingsLayoutPath, 'utf8');
const settingsPage = readContractSource(settingsPagePath);
const failures = [];

for (const [method, route] of [
  ['get', '/repos/{owner}/{name}/hooks'],
  ['post', '/repos/{owner}/{name}/hooks'],
  ['get', '/repos/{owner}/{name}/hooks/{id}'],
  ['patch', '/repos/{owner}/{name}/hooks/{id}'],
  ['delete', '/repos/{owner}/{name}/hooks/{id}'],
  ['get', '/repos/{owner}/{name}/hooks/{id}/deliveries'],
  ['post', '/repos/{owner}/{name}/hooks/{id}/deliveries/{delivery_id}/redeliver'],
]) {
  const pattern = new RegExp(`${method},[\\s\\S]*path\\s*=\\s*"${route.replaceAll('/', '\\/')}"`);
  if (!pattern.test(backend)) {
    failures.push(`Backend webhook ${method.toUpperCase()} ${route} annotation is missing or changed`);
  }
}

if (!/Path\(\(owner,\s*repo,\s*id,\s*delivery_id\)\):\s*Path<\(String,\s*String,\s*i64,\s*i64\)>/.test(backend)) {
  failures.push('Webhook redelivery handler must destructure owner, repo, hook id, and delivery id path params.');
}

const scopedHelperCalls = backend.match(/resolve_webhook_in_repo\(&state\.db,\s*repo_model\.id,\s*id\)\.await/g) || [];
if (scopedHelperCalls.length < 5 || !backend.includes('hook.repo_id == repo_id')) {
  failures.push('Webhook get/update/delete/deliveries/redeliver handlers must resolve hook ids within the routed repository.');
}

if (!/delivery\.webhook_id\s*==\s*hook\.id/.test(backend)) {
  failures.push('Webhook redelivery must verify the delivery belongs to the routed hook before redelivering.');
}

if (!settingsPage.includes('createWebhookClient(`/repos/${owner}/${repo}/hooks`)')) {
  failures.push('Webhook settings must use the repository-scoped client');
}
for (const [name, method, suffix] of [
  ['list', 'GET', ''], ['create', 'POST', ''], ['get', 'GET', '/${id}'],
  ['update', 'PATCH', '/${id}'], ['remove', 'DELETE', '/${id}'],
  ['deliveries', 'GET', '/${id}/deliveries'],
  ['redeliver', 'POST', '/${id}/deliveries/${deliveryId}/redeliver'],
]) {
  const block = client.split('    ' + name + ':')[1]?.split(/\n    \w+:/)[0] ?? '';
  const target = suffix ? '`${path}' + suffix + '`' : 'path';
  const actual = block.match(/method:\s*'(\w+)'/)?.[1] ?? 'GET';
  if (!block.includes('(' + target) || actual !== method) {
    failures.push('Webhook client route mismatch for ' + name);
  }
}

if (!/settings\/webhooks/.test(settingsLayout)) {
  failures.push('Repository settings nav must expose the webhooks page');
}

for (const call of ['client.list(', 'client.create(', 'client.update(', 'client.remove(']) {
  if (!settingsPage.includes(call)) {
    failures.push(`Webhook settings page must call ${call}`);
  }
}

if (!/selectedEvents\.length === 0/.test(settingsPage)) {
  failures.push('Webhook settings page must require at least one backend event.');
}

if (!/content_type:\s*generic \? contentType : 'json'/.test(settingsPage)) {
  failures.push('Webhook settings page must send backend content_type.');
}

const emittedWebhookEvents = [
  'push',
  'issue.opened',
  'issue.closed',
  'issue.comment',
  'pull_request.opened',
  'pull_request.closed',
  'pull_request.merged',
  'release.created',
  'release.deleted',
  'branch.created',
  'branch.deleted',
  'tag.created',
  'tag.deleted',
  'milestone.closed',
];

for (const eventName of emittedWebhookEvents) {
  if (!settingsPage.includes(`'${eventName}'`)) {
    failures.push(`Webhook settings page must expose emitted backend event ${eventName}.`);
  }
}

for (const staleEventName of ['issues', 'pull_request', 'release']) {
  if (new RegExp(`'${staleEventName}'`).test(settingsPage)) {
    failures.push(`Webhook settings page must not expose aggregate event ${staleEventName}; backend dispatch uses concrete event names.`);
  }
}

if (failures.length > 0) {
  console.error('Webhooks frontend/backend contract failed:');
  for (const failure of failures) {
    console.error(`- ${failure}`);
  }
  process.exit(1);
}

console.log('Webhooks frontend/backend contract ok');
