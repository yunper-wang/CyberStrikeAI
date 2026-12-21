import { useId, useState } from 'react';
import { Button, Input, Select, Space } from '@douyinfe/semi-ui';
import { useLocalStorage } from '../hooks';
import { useT } from '../../lib/i18n';
import { Drawer } from '../ui';
import { emptyAssetFilters } from './AssetFilterBar';

const legacyNames = { q: 'search', risk_level: 'risk', min_vulnerabilities: 'vuln-min', responsible_person: 'responsible', business_system: 'business' };
function unpack(view) {
    if (view.filters) return view;
    const values = view.values || {};
    const filters = emptyAssetFilters();
    for (const field of Object.keys(filters)) {
        const stem = legacyNames[field] || field.replaceAll('_', '-');
        const id = field === 'q' ? 'asset-search' : 'asset-' + stem + '-filter';
        if (values[id]) filters[field] = values[id];
    }
    if (/^\d+$/.test(filters.scan)) filters.scan = 'overdue:' + filters.scan;
    const project = values['asset-project-filter'];
    return { filters, scope: project ? 'project:' + project : 'all' };
}

export default function SavedViews({ filters, scope, onApply }) {
    const t = useT();
    const [stored, setStored] = useLocalStorage('cyberstrike.asset_saved_views', []);
    const views = Array.isArray(stored) ? stored.filter(view => view?.name) : [];
    const labelId = useId();
    const [selected, setSelected] = useState('');
    const [name, setName] = useState(null);
    const save = () => {
        const key = name.trim();
        if (!key) return;
        setStored([...views.filter(view => view.name !== key), { name: key, filters, scope }]);
        setSelected(key);
        setName(null);
    };
    return (
        <Space wrap>
            <span id={labelId} hidden>{t('assets.savedViews')}</span>
            <Select aria-labelledby={labelId} placeholder={t('assets.savedViews')} value={selected || undefined}
                optionList={views.map(view => ({ value: view.name, label: view.name }))}
                onChange={key => { setSelected(key); onApply(unpack(views.find(view => view.name === key))); }} />
            <Button onClick={() => setName('')}>{t('assets.saveCurrentView')}</Button>
            <Button disabled={!selected} onClick={() => { setStored(views.filter(view => view.name !== selected)); setSelected(''); }}>{t('assets.deleteView')}</Button>
            <Drawer visible={name !== null} title={t('assets.saveCurrentView')} width={420} onCancel={() => setName(null)}
                onOk={save} okButtonProps={{ disabled: !name?.trim() }}>
                <Input aria-label={t('assets.savedViews')} value={name || ''} maxLength={60} onChange={setName} onEnterPress={save} />
            </Drawer>
        </Space>
    );
}
