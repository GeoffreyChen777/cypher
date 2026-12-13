/**
 * Folders in the home directory that macOS guards with privacy consent (TCC). The sensitive-file
 * discovery never walks into them, on either walk (ripgrep or the walk without it, see
 * `discover.ts`): without consent their contents cannot be read anyway, and merely listing some of
 * them asks the owner for consent or blocks in the kernel until they answer (the bash hang of
 * docs/development/scan-and-todo.md). Owner decision 2026-12-12; sources and what was checked on a
 * Mac in docs/development/scan-and-todo.md.
 *
 * Each row is one folder, relative to the home directory. `service` names the TCC service that
 * guards it (`SystemPolicyAllFiles` = Full Disk Access only, no prompt; `SystemPolicyAppData` =
 * "would like to access data from other apps", a prompt; `UbiquitousContainers` = iCloud Drive,
 * a prompt; `Photos` = the Photos library). `source` is where the row comes from.
 *
 * Only folders whose whole content is another app's private data belong here: a row hides every
 * file beneath it from the discovery, so a folder where people keep their own keys or projects
 * (Desktop, Documents, Downloads, ~/.ssh, ~/.aws) must never be added.
 */

export interface ProtectedHomeFolder {
  readonly path: string;
  readonly service: "SystemPolicyAllFiles" | "SystemPolicyAppData" | "UbiquitousContainers" | "Photos";
  readonly source: "apple-platform-security" | "apple-dts" | "fda-list" | "eclectic-light";
}

export const PROTECTED_HOME_FOLDERS: readonly ProtectedHomeFolder[] = [
  // Full Disk Access only (Mojave and later).
  { path: "Library/Mail", service: "SystemPolicyAllFiles", source: "eclectic-light" },
  { path: "Library/Messages", service: "SystemPolicyAllFiles", source: "eclectic-light" },
  { path: "Library/Safari", service: "SystemPolicyAllFiles", source: "eclectic-light" },
  { path: "Library/Cookies", service: "SystemPolicyAllFiles", source: "eclectic-light" },
  { path: "Library/Calendars", service: "SystemPolicyAllFiles", source: "eclectic-light" },
  { path: "Library/Suggestions", service: "SystemPolicyAllFiles", source: "eclectic-light" },
  { path: "Library/HomeKit", service: "SystemPolicyAllFiles", source: "fda-list" },
  { path: "Library/IdentityServices", service: "SystemPolicyAllFiles", source: "fda-list" },
  { path: "Library/PersonalizationPortrait", service: "SystemPolicyAllFiles", source: "fda-list" },
  { path: "Library/Metadata/CoreSpotlight", service: "SystemPolicyAllFiles", source: "fda-list" },
  { path: "Library/Metadata/com.apple.IntelligentSuggestions", service: "SystemPolicyAllFiles", source: "fda-list" },
  { path: "Library/Application Support/AddressBook", service: "SystemPolicyAllFiles", source: "fda-list" },
  { path: "Library/Application Support/CallHistoryDB", service: "SystemPolicyAllFiles", source: "fda-list" },
  { path: "Library/Application Support/CallHistoryTransactions", service: "SystemPolicyAllFiles", source: "fda-list" },
  { path: "Library/Application Support/MobileSync", service: "SystemPolicyAllFiles", source: "fda-list" },
  { path: "Library/Application Support/com.apple.TCC", service: "SystemPolicyAllFiles", source: "fda-list" },
  // Other apps' sandbox containers (Sonoma) and app group containers (Sequoia): a consent prompt.
  { path: "Library/Containers", service: "SystemPolicyAppData", source: "apple-dts" },
  { path: "Library/Group Containers", service: "SystemPolicyAppData", source: "apple-dts" },
  // iCloud Drive: a consent prompt (Catalina and later).
  { path: "Library/Mobile Documents", service: "UbiquitousContainers", source: "apple-platform-security" },
  // The Photos library in its default place.
  { path: "Pictures/Photos Library.photoslibrary", service: "Photos", source: "apple-platform-security" },
];
