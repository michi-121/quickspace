import changelog from '../../../../CHANGELOG.md?raw';
import { parseChangelog } from './changelog';

/** CHANGELOG.md as built into this version, newest first. */
export const RELEASES = parseChangelog(changelog);
