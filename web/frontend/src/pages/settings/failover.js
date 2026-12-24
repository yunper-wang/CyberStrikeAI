/**
 * Model failover configuration lives in two historical places:
 * the settings page saves `multi_agent.model_failover_*`, while
 * config.example.yaml documents `multi_agent.runtime.model_failover_*`.
 * The backend honours both, with a present top-level key (even an
 * empty list) winning over the nested one. Mirror that here so the
 * panel shows the chain that will actually run.
 */
export function failoverConfig(config) {
  const multiAgent = config?.multi_agent || {};
  const runtime = multiAgent.runtime || {};
  const pick = key => (multiAgent[key] !== undefined && multiAgent[key] !== null
    ? multiAgent[key]
    : runtime[key]);
  const rawList = pick('model_failover_channels');
  const list = Array.isArray(rawList)
    ? rawList.map(s => String(s).trim()).filter(Boolean)
    : [];
  const retries = String(Math.max(0, Number(pick('model_failover_max_retries')) || 0));
  return { list, retries };
}
