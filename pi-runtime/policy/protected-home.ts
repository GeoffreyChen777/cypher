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
 * a prompt; `Photos` = the Photos library; `MediaLibrary` = the Music and TV apps' libraries). `source` is
 * where the row comes from (`launchd-probe`: measured, a listing that never answered from a launchd job).
 *
 * Only folders whose whole content is another app's private data belong here: a row hides every
 * file beneath it from the discovery, so a folder where people keep their own keys or projects
 * (Desktop, Documents, Downloads, ~/.ssh, ~/.aws) must never be added.
 */

export interface ProtectedHomeFolder {
  readonly path: string;
  readonly service: "SystemPolicyAllFiles" | "SystemPolicyAppData" | "UbiquitousContainers" | "Photos" | "MediaLibrary";
  readonly source: "apple-platform-security" | "apple-dts" | "fda-list" | "eclectic-light" | "launchd-probe";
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
  // Photos' own store: its listing never answered from a launchd job (2026-12-13, agy round 7 A3,
  // docs/development/agy-round-7.md), while every Full Disk Access folder failed at once.
  { path: "Library/Photos", service: "Photos", source: "launchd-probe" },
  // The Music and TV apps' libraries (media library consent): the same launchd probe, the same hang.
  { path: "Music/Music", service: "MediaLibrary", source: "launchd-probe" },
  { path: "Movies/TV", service: "MediaLibrary", source: "launchd-probe" },
];

/**
 * Folders where people keep their own files (so they ARE walked) but that macOS guards with a
 * per-folder consent prompt (TCC `SystemPolicyDesktopFolder` and friends). A process with no one to
 * answer that prompt (a launchd job, such as a dev instance or a headless engine) blocks in the
 * kernel on opening them, for good: ripgrep's walker threads sat in `opendir` on all three, so
 * every home index of a launchd instance was cut at 60 s and left partial (agy round 7 A3, measured
 * by a launchd probe). So each is walked only when a bounded listing in a child process answers
 * (`discover.ts` `probeListing`); one that does not is left out of that walk and named in the index
 * (`unreachable`). That costs nothing: a command run by the same process can't open it either.
 */
export const CONSENT_HOME_FOLDERS: readonly { readonly path: string; readonly service: string }[] = [
  { path: "Desktop", service: "SystemPolicyDesktopFolder" },
  { path: "Documents", service: "SystemPolicyDocumentsFolder" },
  { path: "Downloads", service: "SystemPolicyDownloadsFolder" },
];
