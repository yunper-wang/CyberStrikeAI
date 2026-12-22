import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { readFile } from 'node:fs/promises';
import { extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';

// 开发期静态文件根：rewrite/web/static（logo、i18n 等由后端在生产环境同路径提供）
const staticRoot = fileURLToPath(new URL('../static/', import.meta.url));
const MIME = {
  '.png': 'image/png', '.ico': 'image/x-icon', '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8', '.webmanifest': 'application/manifest+json',
  '.jpg': 'image/jpeg', '.webp': 'image/webp'
};

/**
 * 开发服务器中间件（自写）：
 * - 未设置 CSAI_API_ORIGIN 时，/api/* 直接返回 503 JSON，避免误连未知后端；
 * - /static/<非 app> 从 ../static 读文件（logo/i18n），路径穿越一律拒绝；
 *   /static/app/* 交给 Vite 自身（base 下的 SPA）。
 */
function devStaticAndApiGuard() {
  return {
    name: 'csai-dev-static-and-api-guard',
    configureServer(server) {
      server.middlewares.use(async (req, res, next) => {
        const path = (req.url || '').split('?')[0];
        if (path === '/api' || path.startsWith('/api/')) {
          if (!process.env.CSAI_API_ORIGIN) {
            res.writeHead(503, { 'Content-Type': 'application/json; charset=utf-8' });
            res.end(JSON.stringify({ error: '开发服务器未连接后端，请设置 CSAI_API_ORIGIN。' }));
            return;
          }
          return next(); // 交给下方 proxy
        }
        if (!path.startsWith('/static/') || path.startsWith('/static/app/') || path === '/static/app') {
          return next();
        }
        const rel = normalize(decodeURIComponent(path.slice('/static/'.length)));
        if (rel.startsWith('..') || rel.startsWith('/') || rel.includes('\0')) {
          res.writeHead(400, { 'Content-Type': 'application/json; charset=utf-8' });
          res.end(JSON.stringify({ error: '非法静态路径' }));
          return;
        }
        try {
          const data = await readFile(join(staticRoot, rel));
          res.writeHead(200, {
            'Content-Type': MIME[extname(rel).toLowerCase()] || 'application/octet-stream',
            'Cache-Control': 'no-cache'
          });
          res.end(data);
        } catch {
          res.writeHead(404, { 'Content-Type': 'application/json; charset=utf-8' });
          res.end(JSON.stringify({ error: '静态文件不存在' }));
        }
      });
    }
  };
}

export default defineConfig({
  plugins: [react(), devStaticAndApiGuard()],
  base: '/static/app/',
  build: {
    outDir: '../static/app',
    emptyOutDir: true,
    target: 'es2020',
    chunkSizeWarningLimit: 2000,
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (id.includes('node_modules/react')) return 'react';
          if (id.includes('node_modules/cytoscape')) return 'cytoscape';
          if (id.includes('node_modules/marked') || id.includes('node_modules/dompurify')) return 'markdown';
          return undefined;
        }
      }
    }
  },
  server: {
    port: 5199,
    proxy: process.env.CSAI_API_ORIGIN
      ? { '/api': { target: process.env.CSAI_API_ORIGIN, changeOrigin: true } }
      : undefined
  },
  preview: { port: 5199 }
});
