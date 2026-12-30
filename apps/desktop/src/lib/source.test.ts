import { describe, expect, it } from 'vitest';

import { type AdvisorSettings, type ClaudeStatus, NO_CLAUDE, claudeReady, sourceOf } from './ipc';

const settings = (s: Partial<AdvisorSettings>) => ({ has_key: false, source: null, claude_env: null, ...s }) as AdvisorSettings;
const claude = (c: Partial<ClaudeStatus>): ClaudeStatus => ({ ...NO_CLAUDE, usable: true, signed_in: true, ...c });

describe('who gives the advice', () => {
  it('is the user’s choice, whatever else is there', () => {
    expect(sourceOf(settings({ source: 'claude', has_key: true }), null)).toBe('claude');
    expect(sourceOf(settings({ source: 'open_router' }), claude({}))).toBe('open_router');
  });

  it('is OpenRouter with a key, otherwise Claude Code if it is there', () => {
    expect(sourceOf(settings({ has_key: true }), claude({}))).toBe('open_router');
    expect(sourceOf(settings({}), claude({}))).toBe('claude');
    expect(sourceOf(settings({}), NO_CLAUDE)).toBe('open_router');
    expect(sourceOf(settings({}), null)).toBe('open_router');
  });
});

describe('claudeReady', () => {
  it('needs it there and signed in; a sign-in that could not be asked about is no obstacle', () => {
    expect(claudeReady(settings({}), claude({}))).toBe(true);
    expect(claudeReady(settings({}), claude({ signed_in: null }))).toBe(true);
    expect(claudeReady(settings({}), claude({ signed_in: false }))).toBe(false);
    expect(claudeReady(settings({}), claude({ usable: false }))).toBe(false);
    expect(claudeReady(settings({}), null)).toBe(false);
  });

  it('waits for the choice about API settings, which can cost money', () => {
    const found = claude({ env_names: ['ANTHROPIC_API_KEY'] });
    expect(claudeReady(settings({}), found)).toBe(false);
    expect(claudeReady(settings({ claude_env: false }), found)).toBe(true);
  });
});
