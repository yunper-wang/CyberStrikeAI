import { useEffect, useRef, useState } from 'react';
import { useAuth } from '../lib/auth.jsx';
import { errorMessage } from '../lib/http.js';
import { THEME_OPTIONS, useTheme } from '../lib/theme.js';
import { useI18n } from '../lib/i18n.js';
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
 *
 * 自动填充兼容（2026-12-23 登录被拒修复）：Chrome 自动填充可能只改 DOM value
 * 而不触发 React onChange，受控 state 仍为空/旧值——表现为按钮禁用、填不进、
 * 或提交旧密码被拒。故：输入带显式 id/name 供密码管理器识别；提交以
 * FormData/DOM 实际值为准兜底 state；按钮不因 state 为空禁用；挂载后短轮询
 * 把 DOM 自动填充值同步回 state，避免重渲染把填充值冲掉。
 */
export default function LoginPage() {
  const { t } = useI18n();
  const { login } = useAuth();
  const { preference, setPreference } = useTheme();
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [showPassword, setShowPassword] = useState(false);
  const [error, setError] = useState('');
  const [errorField, setErrorField] = useState(null); // 'username' | 'password' | 'both'
  const [loading, setLoading] = useState(false);
  const submittingRef = useRef(false); // BUG-17 回车重复提交守卫
  const usernameRef = useRef(null);
  const passwordRef = useRef(null);
  const stateRef = useRef({ username: '', password: '' });
  stateRef.current = { username, password };

  // 自动填充同步：DOM 值与 state 不一致时以 DOM 为准（填充不触发 onChange）。
  const syncFromDom = () => {
    const domUsername = usernameRef.current?.value;
    const domPassword = passwordRef.current?.value;
    if (typeof domUsername === 'string' && domUsername !== stateRef.current.username) {
      setUsername(domUsername);
    }
    if (typeof domPassword === 'string' && domPassword !== stateRef.current.password) {
      setPassword(domPassword);
    }
  };

  useEffect(() => {
    // 填充常发生在挂载后数百毫秒内且无事件；短轮询 10 秒兜底，之后靠
    // focus/blur/animationstart 同步与提交时 FormData 兜底。
    syncFromDom();
    const timer = setInterval(syncFromDom, 400);
    const stop = setTimeout(() => clearInterval(timer), 10_000);
    return () => { clearInterval(timer); clearTimeout(stop); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const submit = async e => {
    e.preventDefault();
    if (submittingRef.current) return; // BUG-17 loading 中回车不重复登录
    // 以表单实际值为准：FormData 读 DOM，自动填充未进 state 也能提交正确值。
    const formData = new FormData(e.currentTarget);
    const formUsername = formData.get('username');
    const formPassword = formData.get('password');
    const effectiveUsername = typeof formUsername === 'string' && formUsername !== ''
      ? formUsername : (usernameRef.current?.value ?? username);
    const effectivePassword = typeof formPassword === 'string' && formPassword !== ''
      ? formPassword : (passwordRef.current?.value ?? password);
    if (effectiveUsername !== username) setUsername(effectiveUsername);
    if (effectivePassword !== password) setPassword(effectivePassword);
    if (!effectiveUsername.trim() || !effectivePassword) {
      setError(!effectiveUsername.trim() ? '请输入用户名' : '请输入密码');
      setErrorField(!effectiveUsername.trim() ? 'username' : 'password');
      return;
    }
    submittingRef.current = true;
    setLoading(true);
    setError('');
    setErrorField(null);
    try {
      await login(effectiveUsername, effectivePassword);
    } catch (err) {
      setError(errorMessage(err, '登录失败，请检查用户名和密码'));
      setErrorField('both');
    } finally {
      submittingRef.current = false;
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
        <form className="login-card" method="post" autoComplete="on"
          onSubmit={submit} aria-labelledby="login-title">
          <h2 id="login-title">{t('login.titlePrefix', '登录')}</h2>
          <p className="login-sub">{t('login.subtitle', '使用平台账号继续')}</p>
          {error ? (
            <div id="login-error"><Alert tone="error">{error}</Alert></div>
          ) : null}
          <Field label={t('login.usernameLabel', '用户名')} required inputId="login-username">
            <Input ref={usernameRef} id="login-username" name="username"
              value={username} autoFocus autoComplete="username"
              placeholder="请输入用户名"
              invalid={errorField === 'username' || errorField === 'both'}
              aria-describedby={error ? 'login-error' : undefined}
              onChange={e => setUsername(e.target.value)}
              onInput={e => setUsername(e.target.value)}
              onFocus={syncFromDom} onBlur={syncFromDom}
              onAnimationStart={syncFromDom} />
          </Field>
          <Field label={t('login.passwordLabel', '密码')} required inputId="login-password">
            <div className="login-password">
              <Input ref={passwordRef} id="login-password" name="password"
                type={showPassword ? 'text' : 'password'} value={password}
                autoComplete="current-password"
                placeholder="请输入密码"
                invalid={errorField === 'password' || errorField === 'both'}
                aria-describedby={error ? 'login-error' : undefined}
                onChange={e => setPassword(e.target.value)}
                onInput={e => setPassword(e.target.value)}
                onFocus={syncFromDom} onBlur={syncFromDom}
                onAnimationStart={syncFromDom} />
              <button type="button" className="login-password-toggle"
                aria-label={showPassword ? '隐藏密码' : '显示密码'}
                aria-pressed={showPassword}
                onClick={() => setShowPassword(v => !v)}>
                <Icon name={showPassword ? 'eyeOff' : 'eye'} size={17} />
              </button>
            </div>
          </Field>
          {/* 不因 state 为空禁用：自动填充值可能只在 DOM 里，禁用会挡住提交；
              空值由 submit 校验并给出字段错误。 */}
          <Button variant="primary" type="submit" loading={loading}
            disabled={loading}>
            {loading ? '登录中…' : t('login.submit', '登录')}
          </Button>
        </form>
      </section>
    </div>
  );
}
