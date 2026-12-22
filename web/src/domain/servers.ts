import type { Server, Status } from "./models";

type Router = Pick<Status, "core_only" | "active_server_key" | "vpn_enabled">;

export function supported(router: Pick<Router, "core_only">, server: Server): boolean {
  return !router.core_only || Boolean(server.core);
}

export function protocol(server: Server) {
  return server.core ? "Gofro Core" : "WireGuard";
}

export function serverSearch(server: Server) {
  return `${server.name} ${server.endpoint} ${protocol(server)}`;
}

// Keep the selected profile above the others even if the tunnel lost connectivity.
const states = {
  unsupported: { label: "Недоступен", rank: -1 },
  unknown: { label: "Нет данных", rank: 0 },
  offline: { label: "Отключён", rank: 1 },
  selected: { label: "Выбран", rank: 2 },
  connected: { label: "Подключён", rank: 3 },
  warning: { label: "Нет связи", rank: 4 },
};

export function serverState(router: Router, server: Server, stale: boolean, connected: boolean) {
  const key = stale ? "unknown"
    : !supported(router, server) ? "unsupported"
    : router.active_server_key !== server.public_key ? "offline"
    : !router.vpn_enabled ? "selected"
    : connected ? "connected" : "warning";
  return { key, ...states[key] };
}
