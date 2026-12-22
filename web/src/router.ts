import { createRouter, Router } from "sv-router";

import Layout from "./layout.svelte";
import { Home, Servers, ServerManagement, Routing, Devices, System } from "./pages";

export const { p, navigate, isActive, route } = createRouter({
  layout: Layout,
  "/": Home,
  "/servers": Servers,
  "/server-management": ServerManagement,
  "/routing": Routing,
  "/devices": Devices,
  "/system": System,
  "*": Home,
}, { base: "#" });

// With hash routing sv-router reads search parameters before the fragment.
export function serverManagementPath(key: string): string {
  return `/?server=${encodeURIComponent(key)}${p("/server-management").slice(1)}`;
}

export function rulesPath(): string {
  return `/?section=rules${p("/routing").slice(1)}`;
}

export { Router };
