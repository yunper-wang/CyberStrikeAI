import { useState } from 'react';
import { useAuth } from '../lib/auth.jsx';
import { errorMessage } from '../lib/http.js';
import { THEME_OPTIONS, useTheme } from '../lib/theme.js';
import { Icon } from '../components/icons.jsx';
import { Alert, Button, Field, Input } from '../components/ui.jsx';

export function BrandMark({ size = 20 }) {
  return <Icon name="shield" size={size} strokeWidth={2} />;
}

const LOGIN_POINTS = [
  { icon: 'target', text: '深度测评与攻击链可视化' },
  { icon: 'shield', text: '人机协同审批，敏感操作可控' },
  { icon: 'checklist', text: '批量任务与工作流编排' }
];

/**
 * 登录页 v3：左暖灰品牌区 + 右无框表单，靠留白与字阶。品牌标识为文字/SVG，不依赖 logo 图片。
 * 主题三态在表单区右上角可切换，默认浅色，偏好与登录后共用 cyberstrike-theme。
 */
export default function LoginPage() {
  const { login } = useAuth();
  const { preference, setPreference } = useTheme();
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [showPassword, setShowPassword] = useState(false);
  const [error, setError] = useState('');
  const [errorField, setErrorField] = useState(null); // 'username' | 'password' | 'both'
  const [loading, setLoading] = useState(false);

  const submit = async e => {
    e.preventDefault();
    if (!username.trim() || !password) {
      setError(!username.trim() ? '请输入用户名' : '请输入密码');
      setErrorField(!username.trim() ? 'username' : 'password');
      return;
    }
    setLoading(true);
    setError('');
    setErrorField(null);
    try {
      await login(username, password);
    } catch (err) {
      setError(errorMessage(err, '登录失败，请检查用户名和密码'));
      setErrorField('both');
    } finally {
      setLoading(false);
    }
  };

  return (
    <div className="login-page">
      <section className="login-brand" aria-label="平台介绍">
        <div className="brand-row">
          <span className="brand-mark"><BrandMark size={17} /></span>
          <span>CyberStrikeAI<span className="brand-sub">安全作业平台</span></span>
        </div>
        <div className="login-hero">
          <h1>让每一次攻防作业，<br />都有据可查</h1>
          <p>资产、漏洞、任务与智能体协同的统一安全作业平台，从测评到修复全程留痕。</p>
          <ul className="login-points">
            {LOGIN_POINTS.map(point => (
              <li key={point.text}>
                <span className="login-point-icon"><Icon name={point.icon} size={18} /></span>
                {point.text}
              </li>
            ))}
          </ul>
        </div>
      </section>

      <section className="login-form-side">
        <div className="login-theme" role="group" aria-label="主题">
          {THEME_OPTIONS.map(option => (
            <button key={option.value} type="button"
              aria-pressed={preference === option.value}
              onClick={() => setPreference(option.value)}>
              <Icon name={option.icon} size={14} />{option.label}
            </button>
          ))}
        </div>
        <form className="login-card" onSubmit={submit} aria-labelledby="login-title">
          <h2 id="login-title">登录</h2>
          <p className="login-sub">使用平台账号继续</p>
          {error ? (
            <div id="login-error"><Alert tone="error">{error}</Alert></div>
          ) : null}
          <Field label="用户名" required inputId="login-username">
            <Input value={username} autoFocus autoComplete="username"
              placeholder="请输入用户名"
              invalid={errorField === 'username' || errorField === 'both'}
              aria-describedby={error ? 'login-error' : undefined}
              onChange={e => setUsername(e.target.value)} />
          </Field>
          <Field label="密码" required inputId="login-password">
            <div className="login-password">
              <Input type={showPassword ? 'text' : 'password'} value={password}
                autoComplete="current-password"
                placeholder="请输入密码"
                invalid={errorField === 'password' || errorField === 'both'}
                aria-describedby={error ? 'login-error' : undefined}
                onChange={e => setPassword(e.target.value)} />
              <button type="button" className="login-password-toggle"
                aria-label={showPassword ? '隐藏密码' : '显示密码'}
                aria-pressed={showPassword}
                onClick={() => setShowPassword(v => !v)}>
                <Icon name={showPassword ? 'eyeOff' : 'eye'} size={17} />
              </button>
            </div>
          </Field>
          <Button variant="primary" type="submit" loading={loading}
            disabled={!username.trim() || !password}>
            {loading ? '登录中…' : '登录'}
          </Button>
        </form>
      </section>
    </div>
  );
}
