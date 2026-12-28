import { useCallback, useEffect, useState } from "react";
import { api } from "./api";
import type { PhoneStatus } from "./types";

/** What the user has allowed on this phone, and a way to check it again. */
export function usePhoneStatus(): [PhoneStatus | null, () => void] {
  const [status, setStatus] = useState<PhoneStatus | null>(null);

  const refresh = useCallback(() => {
    api.phoneScheduleStatus().then(setStatus, () => setStatus(null));
  }, []);

  useEffect(() => {
    refresh();
    // Permissions are granted in system screens; re-check on the way back.
    const onVisible = () => document.visibilityState === "visible" && refresh();
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, [refresh]);

  return [status, refresh];
}
