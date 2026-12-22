import { useCallback, useEffect, useRef, useState } from 'react';
import {
  Alert, Button, Confirm, Drawer, Empty, ErrorState, Field, Input,
  SkeletonRows, Table, Tag, Textarea, Toolbar, useToast
} from '../../components/ui.jsx';
import { errorMessage } from '../../lib/http.js';
import { formatBytes } from '../../lib/format.js';
import { fileOp } from './api.js';

/**
 * WebShell 远端文件管理：全部走 POST /webshell/file 的 action 枚举
 * （list/read/write/delete/mkdir/rename，盘点 §5）。
 * list 响应以 { ok, output } 文本为主，结构化 items/entries/files 数组亦兼容；
 * 文本按 Unix ls -l / Windows dir 两种常见形态解析，解析不到时展示原始输出。
 */

function joinPath(base, name) {
  if (!base || base === '.') return name;
  const sep = base.includes('\\') && !base.includes('/') ? '\\' : '/';
  return base.endsWith(sep) ? `${base}${name}` : `${base}${sep}${name}`;
}

function parentPath(path) {
  const trimmed = String(path || '.').replace(/[/\\]+$/, '');
  if (!trimmed || trimmed === '.') return '.';
  const idx = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'));
  if (idx < 0) return '.';
  if (idx === 0) return trimmed[0];
  return trimmed.slice(0, idx) || '.';
}

function baseName(path) {
  const parts = String(path || '').split(/[/\\]/).filter(Boolean);
  return parts[parts.length - 1] || path;
}

/** 解析目录列表文本 → [{name,isDir,size,type}]。 */
export function parseListing(output) {
  const items = [];
  for (const rawLine of String(output || '').split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || /^total\s+\d+$/i.test(line)) continue;
    // Unix: drwxr-xr-x 2 user group 4096 Jan  1 00:00 name
    const unix = /^([dlbcps-][rwxstST-]{9})[.+@]?\s+\d+\s+\S+\s+\S+\s+(\d+)\s+\S+\s+\d+\s+[\d:]+\s+(.+)$/.exec(line);
    if (unix) {
      const name = unix[3].split(' -> ')[0].trim();
      if (name === '.' || name === '..') continue;
      items.push({
        name, isDir: unix[1].startsWith('d'),
        size: unix[1].startsWith('d') ? '' : unix[2],
        type: unix[1].startsWith('d') ? '目录' : '文件'
      });
      continue;
    }
    // Windows: 2024/01/01  00:00    <DIR>          name / 1,234 name
    const win = /^(?:\d{4}[/-]\d{1,2}[/-]\d{1,2}\s+\d{1,2}:\d{2}(?::\d{2})?\s+)?(<DIR>|<JUNCTION>|<SYMLINKD>|[\d,]+)\s+(.+)$/i.exec(line);
    if (win && /<|^\d/.test(win[1])) {
      const name = win[2].trim();
      if (name === '.' || name === '..') continue;
      const isDir = /^</.test(win[1]);
      items.push({ name, isDir, size: isDir ? '' : win[1].replace(/,/g, ''), type: isDir ? '目录' : '文件' });
      continue;
    }
    // 兜底：纯名字一行，尾随 / 视为目录
    if (!/\s{2,}/.test(line) && line.length < 300) {
      const isDir = line.endsWith('/') || line.endsWith('\\');
      const name = line.replace(/[/\\]+$/, '');
      if (name && name !== '.' && name !== '..') {
        items.push({ name, isDir, size: '', type: isDir ? '目录' : '文件' });
      }
    }
  }
  return items;
}

function structuredItems(result) {
  const list = result?.items || result?.entries || result?.files;
  if (!Array.isArray(list)) return null;
  return list.map(item => {
    if (typeof item === 'string') {
      const isDir = item.endsWith('/') || item.endsWith('\\');
      return { name: item.replace(/[/\\]+$/, ''), isDir, size: '', type: isDir ? '目录' : '文件' };
    }
    const isDir = Boolean(item.isDir ?? item.is_dir ?? item.directory
      ?? (item.type === 'dir' || item.type === 'directory'));
    return {
      name: item.name || baseName(item.path || ''),
      isDir,
      size: item.size ?? '',
      type: isDir ? '目录' : '文件'
    };
  }).filter(item => item.name && item.name !== '.' && item.name !== '..');
}

export default function FilesPanel({ connection, canWrite }) {
  const toast = useToast();
  const [path, setPath] = useState('.');
  const [pathInput, setPathInput] = useState('.');
  const [items, setItems] = useState([]);
  const [raw, setRaw] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState(null);
  const [editor, setEditor] = useState(null); // {path, content, mode:'read'|'write', loading, saving}
  const [namePrompt, setNamePrompt] = useState(null); // {kind:'mkdir'|'newfile'|'rename', value, target?}
  const [confirmDelete, setConfirmDelete] = useState(null);
  const [deleting, setDeleting] = useState(false);
  const [nameError, setNameError] = useState('');
  const [nameBusy, setNameBusy] = useState(false);
  const [uploading, setUploading] = useState(false);
  const fileInputRef = useRef(null);
  const seqRef = useRef(0);

  const load = useCallback(async target => {
    const dest = String(target ?? '.').trim() || '.';
    const seq = ++seqRef.current;
    setLoading(true);
    setError(null);
    try {
      const result = await fileOp(connection, { action: 'list', path: dest });
      if (seq !== seqRef.current) return;
      if (result && result.ok === false) {
        throw new Error(result.error || '列目录失败');
      }
      const structured = structuredItems(result);
      const output = typeof result === 'string' ? result : (result?.output || '');
      setItems(structured ?? parseListing(output));
      setRaw(structured ? '' : output);
      setPath(dest);
      setPathInput(dest);
    } catch (err) {
      if (seq === seqRef.current) setError(err);
    } finally {
      if (seq === seqRef.current) setLoading(false);
    }
  }, [connection]);

  useEffect(() => { load('.'); }, [load]);

  const readFile = async target => {
    const result = await fileOp(connection, { action: 'read', path: target });
    if (result && result.ok === false) throw new Error(result.error || '读取失败');
    if (typeof result === 'string') return result;
    return result?.content ?? result?.output ?? '';
  };

  const openEditor = async (target, mode) => {
    setEditor({ path: target, content: '', mode, loading: true, saving: false });
    try {
      const content = await readFile(target);
      setEditor(current => (current?.path === target
        ? { ...current, content: String(content ?? ''), loading: false } : current));
    } catch (err) {
      toast.error(errorMessage(err, '读取文件失败'));
      setEditor(null);
    }
  };

  const saveEditor = async () => {
    if (!editor) return;
    setEditor(current => ({ ...current, saving: true }));
    try {
      const result = await fileOp(connection, {
        action: 'write', path: editor.path, content: editor.content
      });
      if (result && result.ok === false) throw new Error(result.error || '保存失败');
      toast.success('文件已保存');
      setEditor(null);
      load(path);
    } catch (err) {
      toast.error(errorMessage(err, '保存失败'));
      setEditor(current => (current ? { ...current, saving: false } : current));
    }
  };

  const download = async item => {
    const target = joinPath(path, item.name);
    try {
      const content = await readFile(target);
      const blob = new Blob([String(content ?? '')], { type: 'application/octet-stream' });
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = item.name || 'download.bin';
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      toast.success('已开始下载');
    } catch (err) {
      toast.error(errorMessage(err, '下载失败'));
    }
  };

  const submitNamePrompt = async () => {
    const name = String(namePrompt?.value || '').trim();
    if (!name || name === '.' || name === '..' || /[/\\]/.test(name)) {
      setNameError('名称不能为空，且不能包含 / 或 \\，也不能是 . 或 ..。');
      requestAnimationFrame(() =>
        document.querySelector('[aria-invalid="true"]')?.focus?.());
      return;
    }
    setNameError('');
    setNameBusy(true);
    try {
      let result;
      if (namePrompt.kind === 'mkdir') {
        result = await fileOp(connection, { action: 'mkdir', path: joinPath(path, name) });
      } else if (namePrompt.kind === 'newfile') {
        result = await fileOp(connection, { action: 'write', path: joinPath(path, name), content: '' });
      } else {
        result = await fileOp(connection, {
          action: 'rename',
          path: namePrompt.target,
          targetPath: joinPath(parentPath(namePrompt.target), name)
        });
      }
      if (result && result.ok === false) throw new Error(result.error || '操作失败');
      toast.success('操作完成');
      setNamePrompt(null);
      load(path);
    } catch (err) {
      toast.error(errorMessage(err));
    } finally { setNameBusy(false); }
  };

  const remove = async () => {
    const target = confirmDelete;
    setDeleting(true);
    try {
      const result = await fileOp(connection, { action: 'delete', path: target });
      if (result && result.ok === false) throw new Error(result.error || '删除失败');
      toast.success('已删除');
      setConfirmDelete(null);
      load(path);
    } catch (err) {
      toast.error(errorMessage(err, '删除失败'));
    } finally { setDeleting(false); }
  };

  /**
   * 上传：以文本内容走 write action 一次写入。
   * chunk_index 分片语义盘点未确认，不臆造分片协议；大文件/二进制请改用其它通道。
   */
  const onUploadPicked = async event => {
    const file = event.target.files?.[0];
    event.target.value = '';
    if (!file) return;
    if (file.size > 1024 * 1024) {
      toast.warning('文件超过 1MB：分片上传协议未确认，当前仅支持小文本文件一次写入');
      return;
    }
    setUploading(true);
    try {
      const content = await file.text();
      if (content.includes('\0')) {
        toast.warning('检测到二进制内容，文本写入会损坏文件，已取消上传');
        return;
      }
      const result = await fileOp(connection, {
        action: 'write', path: joinPath(path, file.name), content
      });
      if (result && result.ok === false) throw new Error(result.error || '上传失败');
      toast.success(`已上传 ${file.name}`);
      load(path);
    } catch (err) {
      toast.error(errorMessage(err, '上传失败'));
    } finally {
      setUploading(false);
    }
  };

  const columns = [
    {
      key: 'name', label: '名称', ellipsis: true,
      render: row => (
        <Button variant="text" size="sm"
          onClick={() => (row.isDir
            ? load(joinPath(path, row.name))
            : openEditor(joinPath(path, row.name), 'read'))}>
          <span className="mono">{row.name}{row.isDir ? '/' : ''}</span>
        </Button>
      )
    },
    { key: 'type', label: '类型', width: 90, render: row => <Tag tone={row.isDir ? 'info' : 'neutral'}>{row.type}</Tag> },
    {
      key: 'size', label: '大小', width: 110,
      render: row => (row.size === '' || row.size === undefined ? '—' : formatBytes(Number(row.size)))
    }
  ];

  const rowActions = row => {
    const target = joinPath(path, row.name);
    return (
      <>
        {row.isDir ? (
          <Button variant="text" size="sm" onClick={() => load(target)}>打开</Button>
        ) : (
          <>
            <Button variant="text" size="sm" onClick={() => openEditor(target, 'read')}>读取</Button>
            <Button variant="text" size="sm" disabled={!canWrite}
              onClick={() => openEditor(target, 'write')}>编辑</Button>
            <Button variant="text" size="sm" onClick={() => download(row)}>下载</Button>
          </>
        )}
        <Button variant="text" size="sm" disabled={!canWrite}
          onClick={() => setNamePrompt({ kind: 'rename', value: row.name, target })}>重命名</Button>
        <Button variant="text" size="sm" className="danger" disabled={!canWrite}
          onClick={() => setConfirmDelete(target)}>删除</Button>
      </>
    );
  };

  return (
    <div>
      <Toolbar>
        <Button size="sm" icon="chevronLeft" disabled={loading}
          onClick={() => load(parentPath(path))}>上级目录</Button>
        <Button size="sm" icon="refresh" loading={loading} onClick={() => load(path)}>刷新</Button>
        <span style={{ display: 'flex', gap: 6, flex: '1 1 260px', minWidth: 200 }}>
          <Input value={pathInput} aria-label="远端路径" placeholder="远端路径，如 /var/www 或 C:\\inetpub"
            onChange={e => setPathInput(e.target.value)}
            onKeyDown={e => { if (e.key === 'Enter') load(pathInput); }} />
          <Button size="sm" icon="search" onClick={() => load(pathInput)}>列出目录</Button>
        </span>
        <Toolbar.Spacer />
        <Button size="sm" icon="folder" disabled={!canWrite}
          onClick={() => setNamePrompt({ kind: 'mkdir', value: '' })}>新建目录</Button>
        <Button size="sm" icon="plus" disabled={!canWrite}
          onClick={() => setNamePrompt({ kind: 'newfile', value: '' })}>新建文件</Button>
        <Button size="sm" icon="upload" loading={uploading} disabled={!canWrite}
          onClick={() => fileInputRef.current?.click()}>上传文件</Button>
        <input ref={fileInputRef} type="file" hidden onChange={onUploadPicked} />
      </Toolbar>
      <p className="muted small" style={{ marginBottom: 10 }}>
        当前路径：<span className="mono">{path}</span>
        {!canWrite ? '（只读：无 webshell:write 权限，写操作已禁用）' : ''}
      </p>

      {error ? <ErrorState error={error} onRetry={() => load(path)} />
        : loading && !items.length ? <SkeletonRows rows={6} />
          : items.length ? (
            <Table columns={columns} rows={items} rowKey={row => row.name}
              actions={rowActions} actionsWidth={300} emptyTitle="此目录为空" />
          ) : raw.trim() ? (
            <>
              <Alert tone="warning">未能解析目录列表结构，以下为远端原始输出。</Alert>
              <pre className="code-block">{raw}</pre>
            </>
          ) : (
            <Empty title="此目录为空" description="远端未返回任何条目，可切换路径或刷新重试。" />
          )}

      <Drawer open={Boolean(editor)} wide
        title={editor ? `${editor.mode === 'write' ? '编辑' : '查看'} ${editor.path}` : ''}
        onClose={() => setEditor(null)}
        footer={(
          <>
            <Button onClick={() => setEditor(null)}>关闭</Button>
            {editor?.mode === 'write' ? (
              <Button variant="primary" loading={editor.saving} disabled={!canWrite}
                onClick={saveEditor}>保存</Button>
            ) : null}
          </>
        )}>
        {editor?.loading ? <SkeletonRows rows={8} /> : (
          <Textarea code rows={22} value={editor?.content || ''}
            readOnly={editor?.mode !== 'write'}
            onChange={e => setEditor(current => ({ ...current, content: e.target.value }))} />
        )}
      </Drawer>

      <Drawer open={Boolean(namePrompt)}
        title={namePrompt?.kind === 'mkdir' ? '新建目录'
          : namePrompt?.kind === 'newfile' ? '新建文件' : '重命名'}
        onClose={() => setNamePrompt(null)}
        footer={(
          <>
            <Button onClick={() => setNamePrompt(null)} disabled={nameBusy}>取消</Button>
            <Button variant="primary" loading={nameBusy} onClick={submitNamePrompt}>确认</Button>
          </>
        )}>
        <Field label="名称" required hint="不能包含 / 或 \\" error={nameError || undefined}>
          <Input value={namePrompt?.value || ''} autoFocus invalid={Boolean(nameError)}
            onChange={e => {
              setNameError('');
              setNamePrompt(current => ({ ...current, value: e.target.value }));
            }}
            onKeyDown={e => { if (e.key === 'Enter') submitNamePrompt(); }} />
        </Field>
      </Drawer>

      <Confirm open={Boolean(confirmDelete)} title="删除确认" danger confirmLabel="删除"
        loading={deleting}
        message={`确定删除远端路径 ${confirmDelete || ''} 吗？此操作不可恢复。`}
        onConfirm={remove} onCancel={() => setConfirmDelete(null)} />
    </div>
  );
}
