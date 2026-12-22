import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import App from './App.jsx';
import { initTheme } from './lib/theme.js';
import './styles/base.css';

// 渲染前应用主题偏好（index.html 内联脚本已做首帧防闪烁，这里接管运行时监听）
initTheme();

createRoot(document.getElementById('root')).render(
  <StrictMode>
    <App />
  </StrictMode>
);
