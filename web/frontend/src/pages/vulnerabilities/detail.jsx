import { useState } from 'react';
import { api, downloadFile, errorMessage } from '../../lib/http.js';
import { navigate } from '../../lib/router.js';
import { formatNumber, formatTime } from '../../lib/format.js';
import {
  Button, Drawer, ErrorState, Field, JsonView, MarkdownView, SeverityTag,
  SkeletonRows, Tag, Textarea, useToast
} from '../../components/ui.jsx';
import {
  HISTORY_LABELS, VulnStatusTag, hostText, listOf, shortId, useResource
} from './shared.jsx';

/**
 * 漏洞详情抽屉：GET /vulnerabilities/{id}/context 聚合
 * （漏洞本体 + 处置历史 + 归并成员 + 资产匹配），关联项目事实，
 * 下载报告（docx/md），复测（POST retest → 跳对话自动发送）。
 */

const enc = encodeURIComponent;
const RETEST_AUTOSEND_KEY = 'csai-retest-autosend';

function Narrative({ title, content, code }) {
  if (!content) return null;
  return (
    <div style={{ marginTop: 16 }}>
      <h4 style={{ marginBottom: 8 }}>{title}</h4>
      {code
        ? <pre className="json-view" style={{ maxHeight: 320 }}>{String(content)}</pre>
        : <MarkdownView source={content} />}
    </div>
  );
}

function RelatedFacts({ vulnerability }) {
  const factsRes = useResource(
    () => api.get(`/projects/${enc(vulnerability.project_id)}/facts`, {
      related_vulnerability_id: vulnerability.id, limit: 20
    }).catch(() => ({ facts: [] })),
    [vulnerability.id, vulnerability.project_id],
    { skip: !vulnerability.project_id }
  );
  const facts = listOf(factsRes.data, 'facts');
  if (!vulnerability.project_id || !facts.length) return null;
  return (
    <div style={{ marginTop: 20 }}>
      <h4 style={{ marginBottom: 10 }}>关联项目事实（{formatNumber(facts.length)}）</h4>
      {facts.map(fact => (
        <div key={fact.id || fact.fact_key} style={{
          borderBottom: '1px solid var(--hairline-2)', padding: '10px 2px'
        }}>
          <span className="mono small">{fact.fact_key}</span>
          <p className="small" style={{ margin: '6px 0 0' }}>{fact.summary || '—'}</p>
        </div>
      ))}
    </div>
  );
}

export function RetestDrawer({ vuln, onClose }) {
  const toast = useToast();
  const [prompt, setPrompt] = useState(
    `请复测漏洞「${vuln.title || vuln.id}」${vuln.target ? `（目标：${vuln.target}）` : ''}：`
    + '按原复现步骤验证漏洞是否已修复，给出请求/响应证据与明确结论（已修复 / 仍存在）。');
  const [busy, setBusy] = useState(false);
  return (
    <Drawer open title="发起复测" onClose={onClose}
      footer={(
        <>
          <Button onClick={onClose} disabled={busy}>取消</Button>
          <Button variant="primary" loading={busy} disabled={!prompt.trim()}
            onClick={async () => {
              setBusy(true);
              try {
                const result = await api.post(
                  `/vulnerabilities/${enc(vuln.id)}/retest`,
                  { prompt: prompt.trim() });
                const conversationId = result?.conversation?.id;
                if (conversationId) {
                  try {
                    localStorage.setItem(RETEST_AUTOSEND_KEY, JSON.stringify({
                      conversationId, prompt: result.prompt || prompt.trim()
                    }));
                  } catch { /* 本地存储不可用时仍跳转对话 */ }
                  toast.success('复测分支已创建，正在打开对话');
                  navigate('chat', { conversation: conversationId });
                } else {
                  toast.success('复测已发起');
                  onClose();
                }
              } catch (err) {
                toast.error(errorMessage(err, '发起复测失败'));
              } finally {
                setBusy(false);
              }
            }}>创建复测分支</Button>
        </>
      )}>
      <p className="muted small" style={{ marginTop: 0 }}>
        将基于该漏洞创建复测对话分支，提示词会自动发送给 Agent 执行验证。
      </p>
      <Field label="复测提示词" required
        error={!prompt.trim() ? '请填写复测提示词' : undefined}>
        <Textarea rows={7} value={prompt} invalid={!prompt.trim()}
          onChange={e => setPrompt(e.target.value)} />
      </Field>
    </Drawer>
  );
}

export default function VulnDetail({ vulnId, canWrite, onClose, onEdit, onOpenVuln }) {
  const toast = useToast();
  const [format, setFormat] = useState('docx');
  const [downloading, setDownloading] = useState(false);
  const [retestOpen, setRetestOpen] = useState(false);
  const context = useResource(
    () => api.get(`/vulnerabilities/${enc(vulnId)}/context`), [vulnId]);
  const payload = context.data?.vulnerability?.id === vulnId ? context.data : null;
  const vuln = payload?.vulnerability || null;
  const history = Array.isArray(payload?.history) ? payload.history : [];
  const members = Array.isArray(payload?.members) ? payload.members : [];
  const assets = Array.isArray(payload?.assets) ? payload.assets : [];

  const download = async () => {
    if (!vuln || downloading) return;
    setDownloading(true);
    try {
      const name = await downloadFile(`/vulnerabilities/${enc(vuln.id)}/download`,
        { query: { format } });
      toast.success(`下载成功${name ? ` · ${name}` : ''}`);
    } catch (err) {
      toast.error(errorMessage(err, '下载失败'));
    } finally {
      setDownloading(false);
    }
  };

  return (
    <Drawer open wide title={vuln?.title || '漏洞详情'} onClose={onClose}
      footer={vuln ? (
        <>
          <span style={{ display: 'inline-flex', gap: 12, alignItems: 'center', marginRight: 'auto' }}>
            <label className="check-row">
              <input type="radio" name="vuln-download-format" value="docx"
                checked={format === 'docx'} onChange={() => setFormat('docx')} />
              <span>Word（.docx）</span>
            </label>
            <label className="check-row">
              <input type="radio" name="vuln-download-format" value="md"
                checked={format === 'md'} onChange={() => setFormat('md')} />
              <span>Markdown（.md）</span>
            </label>
            <Button icon="download" loading={downloading} onClick={download}>下载报告</Button>
          </span>
          {canWrite ? <Button onClick={() => setRetestOpen(true)}>发起复测</Button> : null}
          {canWrite ? (
            <Button variant="primary" onClick={() => onEdit(vuln)}>编辑漏洞</Button>
          ) : null}
        </>
      ) : null}>
      {context.error && !context.loading ? (
        <ErrorState error={context.error} onRetry={() => context.reload()} />
      ) : context.loading && !vuln ? <SkeletonRows rows={6} />
        : !vuln ? (
          <ErrorState error="未找到该漏洞记录" onRetry={() => context.reload()} />
        ) : (
          <>
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
              <SeverityTag severity={vuln.severity} />
              <VulnStatusTag status={vuln.status} />
              {vuln.type ? <Tag>{vuln.type}</Tag> : null}
              {vuln.archived ? <Tag tone="neutral">已归档</Tag> : null}
              {vuln.case_id ? <Tag tone="info">已归并</Tag> : null}
              <span style={{ flex: 1 }} />
              <Button size="sm" icon="refresh" loading={context.loading}
                onClick={() => context.reload()}>刷新</Button>
            </div>
            <dl className="kv" style={{ marginTop: 16 }}>
              <dt>目标</dt><dd className="mono small">{vuln.target || '—'}</dd>
              {hostText(vuln) ? (<><dt>宿主</dt><dd className="mono small">{hostText(vuln)}</dd></>) : null}
              <dt>漏洞 ID</dt><dd className="mono small">{vuln.id}</dd>
              {vuln.project_id ? (
                <><dt>所属项目</dt>
                  <dd>
                    <button type="button" className="btn btn-text btn-sm"
                      onClick={() => navigate('projects', { id: vuln.project_id })}>
                      打开项目
                    </button>
                    <span className="mono faint small"> {shortId(vuln.project_id, 12)}</span>
                  </dd></>
              ) : null}
              {vuln.conversation_id ? (
                <><dt>来源会话</dt>
                  <dd>
                    <button type="button" className="btn btn-text btn-sm"
                      onClick={() => navigate('chat', { conversation: vuln.conversation_id })}>
                      打开对话
                    </button>
                    <span className="mono faint small"> {shortId(vuln.conversation_id, 12)}</span>
                  </dd></>
              ) : null}
              {vuln.assessment_id ? (
                <><dt>深度测评</dt>
                  <dd>
                    <button type="button" className="btn btn-text btn-sm"
                      onClick={() => navigate('deep-assessments',
                        { id: vuln.assessment_id, tab: 'findings' })}>
                      打开测评
                    </button>
                  </dd></>
              ) : null}
              {[vuln.conversation_tag, vuln.task_tag].filter(Boolean).length ? (
                <><dt>标签</dt>
                  <dd>{[vuln.conversation_tag, vuln.task_tag].filter(Boolean)
                    .map(tag => <Tag key={tag}>{tag}</Tag>)}</dd></>
              ) : null}
              <dt>创建时间</dt><dd>{formatTime(vuln.created_at)}</dd>
              <dt>更新时间</dt><dd>{formatTime(vuln.updated_at)}</dd>
            </dl>

            <Narrative title="确定性指纹" content={vuln.fingerprint} code />
            <Narrative title="描述" content={vuln.description} />
            <Narrative title="影响" content={vuln.impact} />
            <Narrative title="修复建议" content={vuln.recommendation} />
            <Narrative title="前置条件" content={vuln.preconditions} />
            <Narrative title="复现步骤" content={vuln.reproduction_steps} />
            <Narrative title="证据 / POC" content={vuln.evidence} code />
            <Narrative title="复测方式" content={vuln.retest_notes} />
            <Narrative title="复测记录" content={vuln.retest_log} code />

            {history.length ? (
              <div style={{ marginTop: 22 }}>
                <h4 style={{ marginBottom: 10 }}>处置历史（{formatNumber(history.length)}）</h4>
                {history.map((item, index) => (
                  <div key={item.id || index} style={{
                    borderLeft: `3px solid var(--${item.kind === 'retest' ? 'success' : 'border-strong'})`,
                    padding: '4px 0 4px 12px', marginBottom: 12
                  }}>
                    <div style={{ display: 'flex', gap: 8, alignItems: 'baseline', flexWrap: 'wrap' }}>
                      <strong className="small">{HISTORY_LABELS[item.kind] || '记录'}</strong>
                      {item.status ? <VulnStatusTag status={item.status} /> : null}
                      <span className="faint small">{formatTime(item.created_at)}</span>
                      {item.actor ? <span className="muted small">{item.actor}</span> : null}
                    </div>
                    {item.evidence ? (
                      <pre className="json-view" style={{ maxHeight: 200, marginTop: 8 }}>
                        {String(item.evidence)}
                      </pre>
                    ) : null}
                    {item.snapshot ? (
                      <details style={{ marginTop: 8 }}>
                        <summary className="small muted" style={{ cursor: 'pointer' }}>
                          复测时的证据快照
                        </summary>
                        <div style={{ marginTop: 8 }}><JsonView value={item.snapshot} /></div>
                      </details>
                    ) : null}
                  </div>
                ))}
              </div>
            ) : null}

            {assets.length ? (
              <div style={{ marginTop: 22 }}>
                <h4 style={{ marginBottom: 10 }}>资产库匹配（{formatNumber(assets.length)}）</h4>
                {assets.map(asset => (
                  <div key={asset.id || `${asset.host}-${asset.port}`} style={{
                    display: 'flex', gap: 10, alignItems: 'center', marginBottom: 8
                  }}>
                    <span className="mono small">
                      {asset.host || '—'}{asset.port ? `:${asset.port}` : ''}
                    </span>
                    <span className="faint small mono">{shortId(asset.id, 12)}</span>
                    <span style={{ flex: 1 }} />
                    {asset.id ? (
                      <Button variant="text" size="sm"
                        onClick={() => navigate('assets', { tab: 'library', id: asset.id })}>
                        打开资产
                      </Button>
                    ) : null}
                  </div>
                ))}
              </div>
            ) : null}

            {members.length ? (
              <div style={{ marginTop: 22 }}>
                <h4 style={{ marginBottom: 10 }}>
                  {vuln.case_title || '归并成员'}（{formatNumber(members.length)}）
                </h4>
                {members.map(member => (
                  <div key={member.id} style={{ marginBottom: 8 }}>
                    <button type="button" className="btn btn-text btn-sm"
                      disabled={member.id === vuln.id}
                      onClick={() => onOpenVuln(member.id)}>
                      {member.title || member.id}
                    </button>
                    <span className="muted small"> · </span>
                    <VulnStatusTag status={member.status} />
                    {member.id === vuln.id ? <span className="faint small">（当前）</span> : null}
                  </div>
                ))}
              </div>
            ) : null}

            <RelatedFacts vulnerability={vuln} />
          </>
        )}
      {retestOpen && vuln ? (
        <RetestDrawer vuln={vuln} onClose={() => setRetestOpen(false)} />
      ) : null}
    </Drawer>
  );
}
