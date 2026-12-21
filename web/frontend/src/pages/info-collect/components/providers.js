/** 信息收集 provider 配置：默认字段、字段模板与查询示例（与后端 fofa.go 对齐）。 */
export const INFO_PROVIDERS = {
    fofa: {
        label: 'FOFA',
        maxSize: 10000,
        defaultFields: 'host,ip,port,domain,title,protocol,country,region,city,server',
        placeholder: { key: 'infoCollectPage.placeholders.fofa', fallback: 'app="Apache" && country="CN"' },
        fieldPresets: [
            { key: 'infoCollectPage.minFields', fallback: '最小字段', fields: 'host,ip,port,domain' },
            { key: 'infoCollectPage.webCommon', fallback: 'Web 常用', fields: 'host,title,ip,port,domain,protocol,server,icp,country,region,city' },
            { key: 'infoCollectPage.intelEnhanced', fallback: '情报增强', fields: 'host,ip,port,domain,title,protocol,country,region,city,server,asn,org,icp,header,banner' }
        ],
        queryPresets: [
            { key: 'infoCollectPage.presetApache', fallback: 'Apache + 中国', query: { key: 'infoCollectPage.queryPresets.apacheCn', fallback: 'app="Apache" && country="CN"' } },
            { key: 'infoCollectPage.presetLogin', fallback: '登录页 + 中国', query: { key: 'infoCollectPage.queryPresets.loginCn', fallback: 'title="登录" && country="CN"' } },
            { key: 'infoCollectPage.presetDomain', fallback: '指定域名', query: { key: 'infoCollectPage.queryPresets.domain', fallback: 'domain="example.com"' } },
            { key: 'infoCollectPage.presetIp', fallback: '指定 IP', query: { key: 'infoCollectPage.queryPresets.ip', fallback: 'ip="1.1.1.1"' } }
        ],
        supportsFull: true
    },
    zoomeye: {
        label: 'ZoomEye',
        maxSize: 10000,
        defaultFields: 'ip,port,domain,hostname,title,service,app,country,city',
        placeholder: { key: 'infoCollectPage.placeholders.zoomeye', fallback: 'app="Apache" && country="CN"' },
        fieldPresets: [
            { key: 'infoCollectPage.minFields', fallback: '最小字段', fields: 'ip,port,domain,hostname' },
            { key: 'infoCollectPage.webCommon', fallback: 'Web 常用', fields: 'ip,port,domain,hostname,title,service,app,country,city' },
            { key: 'infoCollectPage.intelEnhanced', fallback: '情报增强', fields: 'ip,port,domain,hostname,title,service,app,country,city,org,isp,ssl' }
        ],
        queryPresets: [
            { key: 'infoCollectPage.presetApache', fallback: 'Apache + 中国', query: { key: 'infoCollectPage.queryPresets.apacheCn', fallback: 'app="Apache" && country="CN"' } },
            { key: 'infoCollectPage.presetSsh', fallback: 'SSH 服务', query: { key: 'infoCollectPage.queryPresets.ssh', fallback: 'service="ssh"' } },
            { key: 'infoCollectPage.presetDomain', fallback: '指定域名', query: { key: 'infoCollectPage.queryPresets.domain', fallback: 'domain="example.com"' } },
            { key: 'infoCollectPage.presetIp', fallback: '指定 IP', query: { key: 'infoCollectPage.queryPresets.ip', fallback: 'ip="1.1.1.1"' } }
        ],
        supportsFull: false
    },
    quake: {
        label: 'Quake',
        maxSize: 10000,
        defaultFields: 'ip,port,domain,service.name,service.http.title,location.country_cn,location.province_cn,location.city_cn',
        placeholder: { key: 'infoCollectPage.placeholders.quake', fallback: 'service.name:"http" AND country_cn:"中国"' },
        fieldPresets: [
            { key: 'infoCollectPage.minFields', fallback: '最小字段', fields: 'ip,port,domain' },
            { key: 'infoCollectPage.webCommon', fallback: 'Web 常用', fields: 'ip,port,domain,service.name,service.http.title,location.country_cn,location.city_cn' },
            { key: 'infoCollectPage.intelEnhanced', fallback: '情报增强', fields: 'ip,port,domain,service.name,service.http.title,service.http.server,location.country_cn,location.province_cn,location.city_cn,asn' }
        ],
        queryPresets: [
            { key: 'infoCollectPage.presetHttpCn', fallback: 'HTTP + 中国', query: { key: 'infoCollectPage.queryPresets.quakeHttp', fallback: 'service.name:"http" AND country_cn:"中国"' } },
            { key: 'infoCollectPage.presetPort443', fallback: '443 端口', query: { key: 'infoCollectPage.queryPresets.port443', fallback: 'port:443' } },
            { key: 'infoCollectPage.presetDomain', fallback: '指定域名', query: { key: 'infoCollectPage.queryPresets.quakeDomain', fallback: 'domain:"example.com"' } },
            { key: 'infoCollectPage.presetIp', fallback: '指定 IP', query: { key: 'infoCollectPage.queryPresets.quakeIp', fallback: 'ip:"1.1.1.1"' } }
        ],
        supportsFull: true
    },
    shodan: {
        label: 'Shodan',
        maxSize: 1000,
        defaultFields: 'ip_str,port,hostnames,domains,org,isp,location.country_name,location.city,product,transport',
        placeholder: { key: 'infoCollectPage.placeholders.shodan', fallback: 'product:nginx country:CN' },
        fieldPresets: [
            { key: 'infoCollectPage.minFields', fallback: '最小字段', fields: 'ip_str,port,hostnames,domains' },
            { key: 'infoCollectPage.webCommon', fallback: 'Web 常用', fields: 'ip_str,port,hostnames,domains,product,org,location.country_name,location.city' },
            { key: 'infoCollectPage.intelEnhanced', fallback: '情报增强', fields: 'ip_str,port,hostnames,domains,org,isp,asn,location.country_name,location.city,product,transport,ssl.cert.subject.cn' }
        ],
        queryPresets: [
            { key: 'infoCollectPage.presetNginxCn', fallback: 'Nginx + 中国', query: { key: 'infoCollectPage.queryPresets.nginxCn', fallback: 'product:nginx country:CN' } },
            { key: 'infoCollectPage.presetSsh', fallback: 'SSH 服务', query: { key: 'infoCollectPage.queryPresets.port22', fallback: 'port:22' } },
            { key: 'infoCollectPage.presetCertDomain', fallback: '证书域名', query: { key: 'infoCollectPage.queryPresets.certDomain', fallback: 'ssl.cert.subject.cn:example.com' } },
            { key: 'infoCollectPage.presetAmazon443', fallback: 'Amazon 443', query: { key: 'infoCollectPage.queryPresets.amazon443', fallback: 'org:"Amazon" port:443' } }
        ],
        supportsFull: false
    }
};

export const PROVIDER_OPTIONS = Object.entries(INFO_PROVIDERS)
    .map(([value, config]) => ({ value, label: config.label }));

export function providerConfig(provider) {
    return INFO_PROVIDERS[provider] || INFO_PROVIDERS.fofa;
}

export function defaultVisibleFields(fields, limit = 5) {
    const preferred = ['host', 'ip', 'port', 'domain', 'title', 'protocol', 'server', 'country', 'city'];
    const picked = preferred.filter(field => fields.includes(field));
    const rest = fields.filter(field => !picked.includes(field));
    return [...picked, ...rest].slice(0, limit);
}

/** 从结果行推断目标地址（host/域名/IP）。 */
export function inferTarget(row, fields) {
    if (!row || typeof row !== 'object') return '';
    const pick = names => {
        for (const name of names) {
            const value = row[name];
            if (Array.isArray(value) && value.length) return String(value[0]);
            if (value) return String(value);
        }
        return '';
    };
    const host = pick(['host', 'url', 'hostname']);
    if (host) return host;
    const domain = pick(['domain', 'domains', 'hostnames']);
    if (domain) return domain;
    const ip = pick(['ip', 'ip_str']);
    const port = row.port;
    if (ip) return port ? `${ip}:${port}` : ip;
    return '';
}

export function rowsForIndexes(results, indexes) {
    const set = new Set(indexes.map(Number));
    return (results || []).filter((_, index) => set.has(index));
}

export const FOFA_RESULT_FIELD_LIMIT = 5;
