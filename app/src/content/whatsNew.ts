// Shown once after each update. Newest first; keep entries short and in the
// user's words. Release notes on GitHub are generated from commits.
import type { PlatformText } from "../lib/platform";

export interface Release {
  version: string;
  highlights: PlatformText[];
}

export const RELEASES: Release[] = [
  {
    version: "2.4.0",
    highlights: [
      "On Android, AutoLogin now updates itself. Allow it once under Settings → Updates; on Android 12 and later, updates then install while you're not using the phone.",
    ],
  },
  {
    version: "2.3.1",
    highlights: [
      "On Android, importing accounts from a file and exporting a backup now work with the phone's file picker.",
    ],
  },
  {
    version: "2.3.0",
    highlights: [
      "Fyers is here. Its logins open a browser window: if Fyers asks you to tick a human check, tick it and AutoLogin does the rest.",
    ],
  },
  {
    version: "2.2.0",
    highlights: [
      {
        desktop: "Cirrus can start a login for you: press Log in again in Cirrus when a broker is logged out.",
        mobile: null,
      },
      {
        desktop: "After a login, Cirrus updates your accounts by itself.",
        mobile: null,
      },
    ],
  },
  {
    version: "2.1.1",
    highlights: [
      "Import a Cirrus account copy from a saved JSON or text file on your phone.",
      "Opening AutoLogin from Cirrus is more reliable in mobile browsers and installed PWAs.",
    ],
  },
  {
    version: "2.1.0",
    highlights: [
      "Angel One, Nubra and Kotak Neo accounts log in too.",
      "Angel One uses your own SmartAPI app: send the account from Cirrus to bring its API Key.",
    ],
  },
  {
    version: "2.0.0",
    highlights: [
      "Rebuilt from scratch: logins are faster and use less memory.",
      {
        desktop:
          "Passwords, PINs and TOTP secrets are now encrypted, with the key kept in your computer's keychain, instead of sitting in a plain file.",
        mobile:
          "Passwords, PINs and TOTP secrets are encrypted, with the key protected by this phone's Android Keystore.",
      },
      {
        desktop: "Schedule a daily login — 8:45 AM is recommended — and AutoLogin runs from the tray.",
        mobile:
          "Schedule a daily login — 8:45 AM is recommended. A notification starts it with one tap, or AutoLogin can log in by itself.",
      },
      "Dhan, 5Paisa and Tradejini accounts log in too.",
      "Motilal Oswal's new login needs your API Secret: add it to each Motilal account.",
      "Add accounts by sending them from Cirrus, or by pasting.",
      "Move to a new computer or phone with a password-protected backup.",
      "A screenshot is saved when a login fails, so you can see what went wrong.",
      {
        desktop: "Your AutoLogin 1.x accounts were brought over automatically.",
        mobile: null,
      },
    ],
  },
];
