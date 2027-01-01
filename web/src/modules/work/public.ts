/**
 * The only entry point other modules may import from `modules/work` (C14).
 * Work-internal files (WorkModule, WorktreeCard, BaseMain) import their siblings directly.
 */
export { api } from "./api";
export type { Side, WorktreeView, Listing, Project, LockState, UnlockResult, UnlockStatus } from "./api";
export { useProject, ProjectSwitcher, setActiveProject } from "./project";
