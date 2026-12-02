import { request, type RequestOptions } from './_base.svelte';

export const WEBHOOK_CHANNELS = [
  'ironforge', 'gitea', 'gogs', 'slack', 'discord', 'dingtalk', 'telegram', 'msteams',
  'feishu', 'matrix', 'wechatwork', 'packagist',
] as const;
export type WebhookChannel = (typeof WEBHOOK_CHANNELS)[number];
export const WEBHOOK_TEST_EVENT = 'webhook.test';

export interface Webhook {
  id: number;
  url: string;
  channel?: WebhookChannel;
  content_type: 'json' | 'form' | string;
  secret: string | null;
  has_secret?: boolean;
  active: boolean;
  events: string;
  created_at: string;
  updated_at: string;
}

export interface WebhookDelivery {
  id: number;
  webhook_id: number;
  source_repository?: string;
  event: string;
  delivery_id: string;
  response_status: number | null;
  request_payload: string | null;
  response_body: string | null;
  duration_ms: number | null;
  created_at: string;
}

export interface WebhookPayload {
  url: string;
  channel?: WebhookChannel;
  content_type?: 'json' | 'form';
  secret?: string;
  active?: boolean;
  events: string[];
}

export function createWebhookClient(path: string) {
  return {
    list: (options?: RequestOptions) => request<Webhook[]>(path, options),
    create: (payload: WebhookPayload) =>
      request<Webhook>(path, { method: 'POST', body: JSON.stringify(payload) }),
    get: (id: number, options?: RequestOptions) => request<Webhook>(`${path}/${id}`, options),
    update: (id: number, payload: Partial<WebhookPayload>) =>
      request<Webhook>(`${path}/${id}`, { method: 'PATCH', body: JSON.stringify(payload) }),
    remove: (id: number) => request<void>(`${path}/${id}`, { method: 'DELETE' }),
    deliveries: (id: number, options?: RequestOptions) => request<WebhookDelivery[]>(`${path}/${id}/deliveries`, options),
    testDelivery: (id: number) =>
      request<WebhookDelivery>(`${path}/${id}/test`, { method: 'POST', timeoutMs: 45_000 }),
    redeliver: (id: number, deliveryId: number) =>
      request<{ message: string }>(`${path}/${id}/deliveries/${deliveryId}/redeliver`, { method: 'POST' }),
  };
}

export type WebhookClient = ReturnType<typeof createWebhookClient>;
