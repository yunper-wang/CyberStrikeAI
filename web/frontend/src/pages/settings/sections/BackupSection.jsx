import { useState } from 'react';
import { Banner, Button, Input, Space, Typography } from '@douyinfe/semi-ui';
import { api, downloadFile } from '../../../lib/http';
import { useAuth } from '../../../lib/auth';
import { useT } from '../../../lib/i18n';
import { ErrorBanner, SectionCard } from '../../../components/ui';

export default function BackupSection() {
    const t = useT();
    const { hasPermission } = useAuth();
    const canWrite = hasPermission('config:write');
    const [busy, setBusy] = useState(''), [error, setError] = useState(null), [result, setResult] = useState(null), [file, setFile] = useState(null);
    const [exportPass, setExportPass] = useState(''), [exportConfirm, setExportConfirm] = useState('');
    const [inspectPass, setInspectPass] = useState('');
    const run = async action => {
        setError(null);
        if (action === 'export') {
            if (exportPass.trim().length < 8) {
                setError(new Error(t('backup.passphraseShort', null, '备份加密口令至少需要 8 个非空字符。')));
                return;
            }
            if (exportPass !== exportConfirm) {
                setError(new Error(t('backup.passphraseMismatch', null, '两次输入的备份加密口令不一致。')));
                return;
            }
        } else if (!inspectPass.trim()) {
            setError(new Error(t('backup.inspectPassRequired', null, '请输入备份解密口令。')));
            return;
        }
        setBusy(action);
        try {
            if (action === 'export') {
                await downloadFile('/config/backup/export', { method: 'POST', body: { passphrase: exportPass } });
                setExportPass('');
                setExportConfirm('');
            } else {
                const data = new FormData();
                data.append('file', file);
                data.append('passphrase', inspectPass);
                setResult(await api.post('/config/backup/inspect', data, { timeout: 300000 }));
                setInspectPass('');
            }
        } catch (e) { setError(e); } finally { setBusy(''); }
    };
    return (
        <SectionCard
            title={t('backup.title', null, '备份与迁移')}
            description={t('backup.desc', null, '导出经口令加密（AES-256-GCM + Argon2id）的实例快照，涵盖数据库、Agent 会话、配置、项目工作区、知识库、角色与技能。SQLite 使用一致性快照，且绝不打包明文 data/secret.key。')}
        >
            <Banner
                type="warning"
                closeIcon={null}
                description={t('backup.warning', null, '导出前请暂停全部任务并关闭定时执行。备份包强制使用独立口令加密且不包含 data/secret.key；请将备份口令与主密钥（data/secret.key 或 CSAI_SECRET_KEY）分开妥善保管。当前页面只验证备份，不覆盖运行中的数据。')}
            />
            <div style={{ marginTop: 20, maxWidth: 420 }}>
                <Space vertical align="start" style={{ width: '100%' }}>
                    <Input
                        mode="password"
                        value={exportPass}
                        disabled={!canWrite || !!busy}
                        onChange={setExportPass}
                        placeholder={t('backup.exportPassPlaceholder', null, '输入备份加密口令（至少 8 位）')}
                    />
                    <Input
                        mode="password"
                        value={exportConfirm}
                        disabled={!canWrite || !!busy}
                        onChange={setExportConfirm}
                        placeholder={t('backup.exportConfirmPlaceholder', null, '再次确认备份加密口令')}
                    />
                    <Button theme="solid" disabled={!canWrite || !!busy} loading={busy === 'export'} onClick={() => run('export')}>
                        {t('backup.exportBtn', null, '下载加密实例备份')}
                    </Button>
                </Space>
            </div>
            <Typography.Title heading={5} style={{ marginTop: 24 }}>{t('backup.inspectHeading', null, '验证待恢复备份')}</Typography.Title>
            <Space vertical align="start" style={{ width: '100%', maxWidth: 420 }}>
                <input
                    aria-label={t('backup.chooseFile', null, '选择备份文件')}
                    type="file"
                    accept=".csai-backup,.enc,.gz,.tgz"
                    disabled={!canWrite || !!busy}
                    onChange={e => { setFile(e.target.files?.[0]); setResult(null); }}
                />
                <Input
                    mode="password"
                    value={inspectPass}
                    disabled={!canWrite || !!busy}
                    onChange={setInspectPass}
                    placeholder={t('backup.inspectPassPlaceholder', null, '输入该备份的解密口令')}
                />
                <Button disabled={!file || !canWrite || !!busy} loading={busy === 'inspect'} onClick={() => run('inspect')}>
                    {t('backup.inspectBtn', null, '上传并校验加密备份')}
                </Button>
            </Space>
            <ErrorBanner error={error} />
            {result && (
                <div style={{ marginTop: 16 }}>
                    <Typography.Text strong>
                        {t('backup.inspectPassed', { count: result.manifest?.entries?.length || 0 }, `校验通过：${result.manifest?.entries?.length || 0} 个文件`)}
                    </Typography.Text>
                    <Typography.Paragraph>{result.instructions}</Typography.Paragraph>
                    {(result.manifest?.external_secret_key || result.manifest?.secret_key_excluded) && (
                        <Banner
                            type="warning"
                            closeIcon={null}
                            description={t('backup.externalKeyWarning', null, '此备份不含明文主密钥；恢复前请确保原 data/secret.key 已放回目标 data 目录，或通过环境变量 CSAI_SECRET_KEY 提供原密钥。')}
                        />
                    )}
                </div>
            )}
        </SectionCard>
    );
}
