/// <reference types="vitest/config" />
// With OTEL_LOGS_LAB_AGENT set, the dev server forwards /api to that agent and adds the bearer token
// read from OTEL_LOGS_LAB_TOKEN_FILE (default `.agent-token` here, untracked). Without it, the fake
// plugin answers.

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import type { ServerResponse } from 'node:http';
import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { defineConfig, type Plugin, type ProxyOptions } from 'vite';
import { FAKE_HEADERS } from './src/fake/headers.ts';

const agent = process.env.OTEL_LOGS_LAB_AGENT?.trim() || undefined;
const tokenFile = resolve(import.meta.dirname, process.env.OTEL_LOGS_LAB_TOKEN_FILE ?? '.agent-token');

/** Read on every request, so that a new token applies without a restart. */
function readToken(): string | null {
  try {
    const token = readFileSync(tokenFile, 'utf8').trim();
    return token === '' ? null : token;
  } catch {
    return null;
  }
}

function agentProxy(target: string): ProxyOptions {
  return {
    target,
    changeOrigin: true,
    configure(proxy) {
      proxy.on('proxyReq', (proxyReq) => {
        for (const h of Object.values(FAKE_HEADERS)) proxyReq.removeHeader(h);
        const token = readToken();
        if (token) proxyReq.setHeader('authorization', `Bearer ${token}`);
      });
      proxy.on('proxyRes', (proxyRes) => {
        // Lets the page tell "no token configured" from "token refused".
        proxyRes.headers['x-lab-token'] = readToken() ? 'sent' : 'missing';
      });
      proxy.on('error', (err, _req, res) => {
        const r = res as ServerResponse;
        if (!('writeHead' in r) || r.headersSent) return;
        r.writeHead(502, { 'content-type': 'text/plain', 'x-lab-proxy': 'unreachable' });
        r.end(`cannot reach ${target}: ${err.message}`);
      });
    },
  };
}

/** Loaded through Vite, so that edits to the fake apply without a restart. */
function fakePlugin(): Plugin {
  return {
    name: 'otel-logs-lab-fake',
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        try {
          const mod = (await server.ssrLoadModule('/src/fake/middleware.ts')) as typeof import('./src/fake/middleware.ts');
          await mod.fakeMiddleware()(req, res, next);
        } catch (e) {
          next(e);
        }
      });
    },
  };
}

export default defineConfig({
  plugins: [react(), tailwindcss(), ...(agent ? [] : [fakePlugin()])],
  server: {
    host: '127.0.0.1',
    ...(agent ? { proxy: { '/api': agentProxy(agent) } } : {}),
  },
  build: {
    sourcemap: true,
  },
  test: {
    include: ['src/**/*.test.{ts,tsx}'],
    environment: 'node',
  },
});
