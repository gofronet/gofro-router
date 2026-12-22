import type { Server, Status } from "./models";

type Router = Pick<Status, "active_server_key" | "vpn_enabled">;

export function serverSearch(server: Server) {
  return `${server.name} ${server.endpoint} Gofro Core`;
}

// Keep the selected profile above the others even if the tunnel lost connectivity.
const states = {
  unknown: { label: "Нет данных", rank: 0 },
  offline: { label: "Отключён", rank: 1 },
  selected: { label: "Выбран", rank: 2 },
  connected: { label: "Подключён", rank: 3 },
  warning: { label: "Нет связи", rank: 4 },
};

export function serverState(router: Router, server: Server, stale: boolean, connected: boolean) {
  const key = stale ? "unknown"
    : router.active_server_key !== server.public_key ? "offline"
    : !router.vpn_enabled ? "selected"
    : connected ? "connected" : "warning";
  return { key, ...states[key] };
}
