import { useCallback, useEffect, useRef, useState } from 'react';
import { api, errorMessage } from '../lib/http.js';
import { formatNumber, formatTime } from '../lib/format.js';
import {
  stageCountsText, stageStatusMeta, summarizeCoverage
} from '../lib/methodology.js';
import {
  Alert, Button, Card, Empty, Input, SkeletonRows, Tag, useToast
} from './ui.jsx';

/**
 * 22 阶段方法论覆盖清单（增强第三批）。
 * 判定口径：有工具执行/漏洞/已绑定证据记录命中阶段才算测过，无记录即未测；
 * 不适用须人工标记并说明，已有证据的阶段后端拒绝标记（409）。
 * 旧后端无此端点时显示暂不可用，不伪造覆盖。
 */
export default function MethodologyCoverage({ canWrite }) {
  const toast = useToast();
  const [state, setState] = useState({ status: 'loading', data: null, error: '' });
  const [editingKey, setEditingKey] = useState('');
  const [reason, setReason] = useState('');
  const [busyKey, setBusyKey] = useState('');
  const seq = useRef(0);

  const load = useCallback(async () => {
    const id = ++seq.current;
    setState(s => ({ ...s, status: s.data ? 'ok' : 'loading' }));
    try {
      const data = await api.get('/methodology/coverage');
      if (id === seq.current) setState({ status: 'ok', data, error: '' });
    } catch (err) {
      if (id === seq.current) {
        setState({ status: 'error', data: null, error: errorMessage(err, '请求失败') });
      }
    }
  }, []);

  useEffect(() => { load(); }, [load]);

  const mark = async (stage, notApplicable) => {
    if (busyKey) return;
    if (notApplicable && !reason.trim()) {
      toast.warning('标记不适用必须填写说明');
      return;
    }
    setBusyKey(stage.key);
    try {
      const data = await api.put('/methodology/coverage/marks', {
        stage_key: stage.key,
        not_applicable: notApplicable,
        reason: notApplicable ? reason.trim() : ''
      });
      setState({ status: 'ok', data, error: '' });
      setEditingKey('');
      setReason('');
      toast.success(notApplicable
        ? `「${stage.name}」已标记为不适用`
        : `「${stage.name}」已取消不适用标记`);
    } catch (err) {
      toast.error(errorMessage(err, '保存标记失败'));
    } finally {
      setBusyKey('');
    }
  };

  const summary = summarizeCoverage(state.data);
  const stages = Array.isArray(state.data?.stages) ? state.data.stages : [];

  return (
    <Card title="方法论覆盖清单（22 阶段）" extra={(
      <Button variant="text" size="sm" icon="refresh"
        loading={state.status === 'loading'} onClick={load}>刷新</Button>
    )}>
      {state.status === 'loading' ? <SkeletonRows rows={5} />
        : state.status === 'error' ? (
          <Empty icon="alert" title="覆盖清单暂不可用"
            description={`数据加载失败：${state.error}。后端重建后该清单才可用，此处不伪造覆盖。`}
            action={<Button size="sm" icon="refresh" onClick={load}>重试</Button>} />
        ) : (
          <>
            <p className="small" style={{ margin: '0 0 6px' }} role="status">
              测过 <b>{formatNumber(summary.tested)}</b> / 适用 {formatNumber(summary.applicable)} 阶段
              {summary.percent !== null ? `（${summary.percent}%）` : ''}
              {' · '}未测 {formatNumber(summary.untested)}
              {' · '}不适用 {formatNumber(summary.notApplicable)}
            </p>
            <p className="muted small" style={{ margin: '0 0 14px' }}>
              {state.data?.criterion
                || '测过 = 有工具执行/漏洞/已绑定证据记录；无记录即未测，不冒充覆盖。'}
            </p>
            <div style={{
              display: 'grid', gap: '0 28px',
              gridTemplateColumns: 'repeat(auto-fit, minmax(320px, 1fr))'
            }}>
              {stages.map((stage, index) => {
                const meta = stageStatusMeta(stage.status);
                const editing = editingKey === stage.key;
                return (
                  <div key={stage.key} style={{
                    borderBottom: '1px solid var(--hairline-2)', padding: '9px 2px',
                    minWidth: 0
                  }}>
                    <div style={{
                      display: 'flex', gap: 8, alignItems: 'baseline', flexWrap: 'wrap'
                    }}>
                      <span className="faint small">{index + 1}</span>
                      <b className="small">{stage.name}</b>
                      <Tag tone={meta.tone} dot>{meta.label}</Tag>
                      <span style={{ flex: 1 }} />
                      {canWrite && stage.status === 'untested' && !editing ? (
                        <Button variant="text" size="sm"
                          onClick={() => { setEditingKey(stage.key); setReason(''); }}>
                          标记不适用
                        </Button>
                      ) : null}
                      {canWrite && stage.status === 'not_applicable' ? (
                        <Button variant="text" size="sm" loading={busyKey === stage.key}
                          onClick={() => mark(stage, false)}>
                          取消不适用
                        </Button>
                      ) : null}
                    </div>
                    <p className="muted small" style={{ margin: '4px 0 0 22px' }}>
                      {stage.description}
                    </p>
                    <p className="faint small" style={{ margin: '3px 0 0 22px' }}>
                      {stageCountsText(stage)}
                      {stage.status === 'not_applicable' && stage.not_applicable_reason
                        ? ` · 不适用说明：${stage.not_applicable_reason}` : ''}
                      {stage.status === 'not_applicable' && stage.marked_by
                        ? `（${stage.marked_by}${stage.marked_at
                          ? ` · ${formatTime(stage.marked_at)}` : ''}）` : ''}
                    </p>
                    {editing ? (
                      <div style={{ margin: '8px 0 2px 22px' }}>
                        <Input value={reason} aria-label={`「${stage.name}」不适用说明`}
                          placeholder="不适用说明（必填），例如：目标无文件上传功能"
                          onChange={e => setReason(e.target.value)} />
                        <div style={{
                          display: 'flex', gap: 8, justifyContent: 'flex-end', marginTop: 8
                        }}>
                          <Button size="sm" disabled={Boolean(busyKey)}
                            onClick={() => setEditingKey('')}>取消</Button>
                          <Button size="sm" variant="primary"
                            loading={busyKey === stage.key} disabled={!reason.trim()}
                            onClick={() => mark(stage, true)}>确认不适用</Button>
                        </div>
                      </div>
                    ) : null}
                  </div>
                );
              })}
            </div>
            {summary.untested > 0 ? (
              <div style={{ marginTop: 14 }}>
                <Alert tone="warning">
                  仍有 {formatNumber(summary.untested)} 个阶段未测（无工具执行/漏洞/证据记录）。
                  未测不等于无风险，交付前请逐项补测或标记不适用并说明。
                </Alert>
              </div>
            ) : null}
          </>
        )}
    </Card>
  );
}
