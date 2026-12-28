import { api } from "../lib/api";
import { usePhoneStatus } from "../lib/usePhoneStatus";
import "./PhoneScheduleSetup.css";

/** Phone-only part of Updates: the one permission it needs, or its limits. */
export function PhoneUpdateSetup({ automatic }: { automatic: boolean }) {
  const [status, refresh] = usePhoneStatus();
  if (!status) return null;

  if (!status.install_updates) {
    return (
      <ul className="phone-needs" aria-label="Needed for updates">
        <li>
          <div>
            <strong>Install unknown apps</strong>
            <small>Android needs this before AutoLogin can install its own updates.</small>
          </div>
          <button className="button" onClick={() => api.openPhoneSetting("installUpdates").finally(refresh)}>
            Allow
          </button>
        </li>
      </ul>
    );
  }
  if (automatic && !status.silent_updates) {
    return <p className="muted">This Android version needs a tap for each update. AutoLogin tells you when one is out.</p>;
  }
  return null;
}
