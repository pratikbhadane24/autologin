// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Catalog, FieldSpec } from "../lib/types";
import { AccountDrawer } from "./AccountDrawer";

vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ readText: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ ask: vi.fn() }));
vi.mock("../lib/api", () => ({ api: {} }));

const field = (key: string, label: string): FieldSpec => ({
  key,
  label,
  required: true,
  secret: false,
  totp: false,
  from_cirrus: false,
  pattern: null,
  placeholder: null,
  help: null,
});

const FYERS_HELP = "Fyers logins open a browser window.";

const catalog: Catalog = {
  default_tenant: "cirrus",
  manifest_version: 1,
  tenants: [{ id: "cirrus", name: "Cirrus" }],
  brokers: [
    { id: "zerodha", name: "Zerodha", kind: "browser", coming_soon: false, help: null, fields: [field("client_id", "User ID")] },
    { id: "fyers", name: "Fyers", kind: "browser", coming_soon: false, help: FYERS_HELP, fields: [field("client_id", "Fyers ID")] },
  ],
};

afterEach(cleanup);

describe("AccountDrawer", () => {
  it("shows the chosen broker's help under the broker picker", () => {
    render(<AccountDrawer catalog={catalog} account={null} onClose={vi.fn()} onSaved={vi.fn()} />);
    expect(screen.queryByText(FYERS_HELP)).toBeNull();

    fireEvent.change(screen.getByLabelText("Broker"), { target: { value: "fyers" } });

    expect(screen.getByText(FYERS_HELP)).toBeTruthy();
  });
});
