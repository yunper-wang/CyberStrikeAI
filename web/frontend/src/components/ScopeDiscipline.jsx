import { useState } from 'react';
import {
  Alert, Button, Card, Checkbox, Drawer, Field, Input, Tag, Textarea, useToast
} from './ui.jsx';
import { errorMessage } from '../lib/http.js';
import { formatNumber, formatTime } from '../lib/format.js';
import {
  budgetSummary, formFromDiscipline, missingAcceptance, payloadFromForm,
  validateDisciplineForm
} from '../lib/scope-discipline.js';

/**
 * 目标与范围纪律共享组件（增强第二批）：授权范围/授权人/确认勾选、
 * 验收条目（增删/逐条达成/证据说明）、时间与花费预算。
 * A 设计语言：发丝线分隔、pill 控件、无大框框。
 */

let itemSeq = 0;
function nextItemId(items) {
  itemSeq += 1;
  let id = `a${items.length + itemSeq}`;
  while (items.some(item => item.id === id)) {
    itemSeq += 1;
    id = `a${items.length + itemSeq}`;
  }
  return id;
}

export function AcceptanceEditor({ items, onChange, error, showAchieved = true }) {
  const update = (index, patch) => onChange(items.map((item, i) => (
    i === index ? { ...item, ...patch } : item
  )));
  return (
    <div>
      {items.map((item, index) => (
        <div key={item.id || index} style={{
          padding: '10px 0',
          borderBottom: index < items.length - 1
            ? '1px solid var(--hairline-2)' : 'none'
        }}>
          <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
            {showAchieved ? (
              <Checkbox checked={item.achieved} ariaLabel={`验收条目 ${index + 1} 已达成`}
                onChange={v => update(index, { achieved: v })} />
            ) : null}
            <span className="muted small" style={{ flex: 'none' }}>{index + 1}.</span>
            <span style={{ flex: 1, minWidth: 0 }}>
              <Input value={item.text} placeholder="可核验的验收标准，例如：登录页检查完成并沉淀事实"
                aria-label={`验收条目 ${index + 1}`}
                onChange={e => update(index, { text: e.target.value })} />
            </span>
            <Button size="sm" variant="text" className="danger"
              disabled={items.length <= 1}
              onClick={() => onChange(items.filter((_, i) => i !== index))}>
              删除
            </Button>
          </div>
          {showAchieved ? (
            <div style={{ marginLeft: 52, marginTop: 6 }}>
              <Input value={item.evidenceNote || ''}
                placeholder="证据说明（达成依据：事实/回执/报告位置）"
                aria-label={`验收条目 ${index + 1} 证据说明`}
                onChange={e => update(index, { evidenceNote: e.target.value })} />
              {item.achieved && (item.achievedBy || item.achievedAt) ? (
                <div className="muted small" style={{ marginTop: 4 }}>
                  已达成{item.achievedBy ? ` · ${item.achievedBy}` : ''}
                  {item.achievedAt ? ` · ${formatTime(item.achievedAt)}` : ''}
                </div>
              ) : null}
            </div>
          ) : null}
        </div>
      ))}
      <Button size="sm" icon="plus" style={{ marginTop: 8 }}
        onClick={() => onChange([...items, {
          id: nextItemId(items), text: '', achieved: false, evidenceNote: ''
        }])}>
        添加验收条目
      </Button>
      {error ? (
        <div className="small" role="alert"
          style={{ color: 'var(--danger)', marginTop: 6 }}>{error}</div>
      ) : null}
    </div>
  );
}

/** 创建/编辑表单中的纪律字段组。value 为 form 形态，见 scope-discipline.js。 */
export function ScopeDisciplineFields({ value, onChange, errors = {}, idPrefix = 'scope' }) {
  const set = patch => onChange({ ...value, ...patch });
  return (
    <div>
      <h4 style={{ margin: '18px 0 4px' }}>目标与范围纪律</h4>
      <p className="muted small" style={{ marginTop: 0 }}>
        授权范围外的目标会被拦截；范围或授权人变更后需重新勾选确认，未确认不能启动。
        验收条目未全部达成不能标记完成。
      </p>
      <Field label="授权范围（目标清单，每行一条）" required
        hint="支持 URL、域名、域名:端口、IPv4、IPv4 CIDR、*.域名（含子域）；裸域名只授权本身"
        error={errors.targetsText} htmlFor={`${idPrefix}-targets`}>
        <Textarea id={`${idPrefix}-targets`} rows={3} value={value.targetsText}
          invalid={Boolean(errors.targetsText)}
          placeholder={'example.com\n*.internal.example.org\n10.0.0.0/24'}
          onChange={e => set({ targetsText: e.target.value, confirmed: false })} />
      </Field>
      <div className="form-grid">
        <Field label="授权人" required error={errors.authorizer}
          htmlFor={`${idPrefix}-authorizer`}>
          <Input id={`${idPrefix}-authorizer`} value={value.authorizer}
            invalid={Boolean(errors.authorizer)} placeholder="授权方姓名或部门"
            onChange={e => set({ authorizer: e.target.value, confirmed: false })} />
        </Field>
        <Field label="时间预算上限（分钟，0 未设置）"
          hint="超限自动暂停并提示；提高预算后可继续"
          error={errors.timeBudgetMinutes} htmlFor={`${idPrefix}-time-budget`}>
          <Input id={`${idPrefix}-time-budget`} type="number" min={0}
            value={value.timeBudgetMinutes}
            invalid={Boolean(errors.timeBudgetMinutes)}
            onChange={e => set({ timeBudgetMinutes: e.target.value })} />
        </Field>
        <Field label="花费预算上限（元，0 未设置）"
          hint="无真实计费源：仅记录上限与提醒口径，实际花费未接入，不做估算冒充"
          error={errors.costBudgetYuan} htmlFor={`${idPrefix}-cost-budget`}>
          <Input id={`${idPrefix}-cost-budget`} type="number" min={0} step="0.01"
            value={value.costBudgetYuan}
            invalid={Boolean(errors.costBudgetYuan)}
            onChange={e => set({ costBudgetYuan: e.target.value })} />
        </Field>
      </div>
      <Field label="目标验收标准（可核验条目）" required>
        <AcceptanceEditor items={value.acceptanceItems}
          error={errors.acceptanceItems}
          onChange={items => set({ acceptanceItems: items })} />
      </Field>
      {errors.outside ? (
        <div style={{ margin: '10px 0' }} id="scope-outside-error" tabIndex={-1}>
          <Alert tone="error">{errors.outside}</Alert>
        </div>
      ) : null}
      <Checkbox checked={value.confirmed}
        label="我确认上述目标已获得授权，测试范围不超出授权清单"
        onChange={v => set({ confirmed: v })} />
      {errors.confirmed ? (
        <div className="small" role="alert"
          style={{ color: 'var(--danger)', marginTop: 6 }}>{errors.confirmed}</div>
      ) : null}
    </div>
  );
}

export function AuthorizationTag({ discipline }) {
  if (discipline?.valid) return <Tag tone="success" dot>授权已确认</Tag>;
  if (discipline?.authorizationConfirmed) {
    return <Tag tone="warning" dot>范围已变更 · 待重新确认</Tag>;
  }
  return <Tag tone="warning" dot>{discipline?.legacy ? '授权未确认（存量）' : '授权未确认'}</Tag>;
}

/**
 * 纪律面板：展示授权/验收/预算，编辑抽屉保存，标记完成（闸门说明）。
 * onSave(payload) / onComplete() 由调用方映射到各自接口。
 */
export function ScopeDisciplinePanel({
  discipline, canWrite, status, texts = [], onSave, onComplete
}) {
  const toast = useToast();
  const [editOpen, setEditOpen] = useState(false);
  const [form, setForm] = useState(null);
  const [errors, setErrors] = useState({});
  const [saving, setSaving] = useState(false);
  const [completing, setCompleting] = useState(false);
  const [completeError, setCompleteError] = useState(''); // BUG-R10 闸门拦截原地可见
  const missing = missingAcceptance(discipline.acceptanceItems);
  const running = status === 'running' || status === 'pausing' || status === 'cancelling';

  const openEdit = () => {
    const next = formFromDiscipline(discipline);
    if (!next.acceptanceItems.length) {
      next.acceptanceItems = [{ id: 'a1', text: '', achieved: false, evidenceNote: '' }];
    }
    setForm(next);
    setErrors({});
    setEditOpen(true);
  };

  const save = async () => {
    const { errors: nextErrors, targets } = validateDisciplineForm(form, texts);
    setErrors(nextErrors);
    if (Object.keys(nextErrors).length) {
      toast.error('请修正标红的字段后再保存');
      return;
    }
    setSaving(true);
    try {
      await onSave(payloadFromForm(form, targets));
      toast.success(form.confirmed
        ? '目标与范围已保存并确认'
        : '目标与范围已保存（未确认时不能启动）');
      setEditOpen(false);
    } catch (err) {
      toast.error(errorMessage(err, '保存目标与范围失败'));
    } finally {
      setSaving(false);
    }
  };

  const complete = async () => {
    // BUG-R10: 验收未达成先原地明示缺哪几条，不静默无反馈。
    if (missing.length) {
      const text = `目标验收未达成（缺 ${missing.length} 条：${missing.filter(Boolean).join('；') || '验收条目未达成'}），不能标记完成`;
      setCompleteError(text);
      toast.error(text);
      return;
    }
    setCompleteError('');
    setCompleting(true);
    try {
      await onComplete();
      toast.success('已标记完成');
    } catch (err) {
      const text = errorMessage(err, '标记完成失败');
      setCompleteError(text);
      toast.error(text);
    } finally {
      setCompleting(false);
    }
  };

  return (
    <Card title="目标与范围" pad
      extra={canWrite ? (
        <span style={{ display: 'inline-flex', gap: 8 }}>
          {onComplete && status !== 'completed' ? (
            <Button size="sm" loading={completing} disabled={running}
              title={missing.length
                ? `验收未达成（缺 ${missing.length} 条），不能标记完成`
                : '验收已全部达成，可标记完成'}
              onClick={complete}>
              标记完成
            </Button>
          ) : null}
          <Button size="sm" disabled={running}
            title={running ? '运行中不能变更授权范围，请先暂停' : undefined}
            onClick={openEdit}>
            编辑范围与验收
          </Button>
        </span>
      ) : null}>
      {completeError ? (
        <div style={{ marginBottom: 12 }}>
          <Alert tone="error">{completeError}</Alert>
        </div>
      ) : null}
      <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
        <AuthorizationTag discipline={discipline} />
        <Tag tone={missing.length ? 'warning' : 'success'} dot>
          验收 {formatNumber(discipline.acceptanceItems.filter(i => i.achieved).length)}
          /{formatNumber(discipline.acceptanceItems.length)} 已达成
        </Tag>
        <span className="muted small">{budgetSummary(discipline)}</span>
      </div>
      {!discipline.valid ? (
        <div style={{ marginTop: 12 }}>
          <Alert tone="warning">
            {discipline.legacy
              ? '存量任务无授权信息，默认未确认：补齐授权目标清单与授权人并勾选确认后才能启动/继续。'
              : '授权范围未确认或已变更：重新勾选确认后才能启动/继续，未确认时后端将拦截。'}
          </Alert>
        </div>
      ) : null}
      <dl className="kv" style={{ marginTop: 14 }}>
        <dt>授权目标</dt>
        <dd style={{ whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>
          {discipline.authorizedTargets.length
            ? discipline.authorizedTargets.join('\n') : '未填写'}
        </dd>
        <dt>授权人</dt>
        <dd>{discipline.authorizer || '未填写'}</dd>
        {discipline.confirmedBy ? (
          <>
            <dt>确认记录</dt>
            <dd>
              {discipline.confirmedBy}
              {discipline.confirmedAt ? ` · ${formatTime(discipline.confirmedAt)}` : ''}
              {discipline.scopeHash
                ? <span className="mono small"> · 范围快照 {discipline.scopeHash.slice(0, 12)}…</span>
                : null}
            </dd>
          </>
        ) : null}
      </dl>
      <h4 style={{ margin: '16px 0 4px' }}>验收标准</h4>
      {discipline.acceptanceItems.length ? discipline.acceptanceItems.map((item, index) => (
        <div key={item.id || index} style={{
          display: 'flex', gap: 8, alignItems: 'flex-start', padding: '7px 0',
          borderBottom: index < discipline.acceptanceItems.length - 1
            ? '1px solid var(--hairline-2)' : 'none'
        }}>
          <Tag tone={item.achieved ? 'success' : 'neutral'} dot>
            {item.achieved ? '已达成' : '未达成'}
          </Tag>
          <span style={{ flex: 1, minWidth: 0 }}>
            <span style={{ overflowWrap: 'anywhere' }}>{item.text}</span>
            {item.evidenceNote ? (
              <span className="muted small" style={{ display: 'block' }}>
                证据：{item.evidenceNote}
                {item.achievedBy ? ` · ${item.achievedBy}` : ''}
                {item.achievedAt ? ` · ${formatTime(item.achievedAt)}` : ''}
              </span>
            ) : null}
          </span>
        </div>
      )) : <p className="muted small">尚未设置验收标准，未达成前不能标记完成。</p>}
      {missing.length && status !== 'completed' ? (
        <p className="muted small">
          {`目标未达成不许标记完成：还缺 ${missing.length} 条（${missing.filter(Boolean).join('；') || '验收条目未达成'}）。`}
        </p>
      ) : null}

      {editOpen && form ? (
        <Drawer open wide title="编辑目标与范围" onClose={() => setEditOpen(false)}
          footer={(
            <>
              <Button onClick={() => setEditOpen(false)} disabled={saving}>取消</Button>
              <Button variant="primary" loading={saving} onClick={save}>保存</Button>
            </>
          )}>
          <ScopeDisciplineFields value={form} errors={errors}
            onChange={next => { setForm(next); setErrors({}); }} />
          <p className="muted small">
            仅修改验收条目或预算、无需重新勾选时将保留原授权确认；
            修改授权目标或授权人后必须重新勾选确认，否则不能启动/继续。
          </p>
        </Drawer>
      ) : null}
    </Card>
  );
}
