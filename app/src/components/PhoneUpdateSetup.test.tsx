// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { api } from "../lib/api";
import type { PhoneStatus } from "../lib/types";
import { PhoneUpdateSetup } from "./PhoneUpdateSetup";

const ready: PhoneStatus = {
  notifications: true,
  exact_alarms: true,
  overlay: true,
  battery_unrestricted: true,
  install_updates: true,
  silent_updates: true,
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("asks for the install permission and opens its setting", async () => {
  vi.spyOn(api, "phoneScheduleStatus").mockResolvedValue({ ...ready, install_updates: false });
  const open = vi.spyOn(api, "openPhoneSetting").mockResolvedValue();
  render(<PhoneUpdateSetup automatic />);
  fireEvent.click(await screen.findByRole("button", { name: "Allow" }));
  expect(open).toHaveBeenCalledWith("installUpdates");
});

it("says when this Android version needs a tap for each update", async () => {
  vi.spyOn(api, "phoneScheduleStatus").mockResolvedValue({ ...ready, silent_updates: false });
  render(<PhoneUpdateSetup automatic />);
  expect(await screen.findByText(/needs a tap for each update/)).toBeTruthy();
});
