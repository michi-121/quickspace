import { expect, test } from 'vitest';
import { installLabel } from './ipc';

test('the install button says how far it is', () => {
  expect(installLabel('1.4.0', null)).toBe('Install 1.4.0');
  expect(installLabel('1.4.0', -1)).toBe('Downloading…');
  expect(installLabel('1.4.0', 42)).toBe('Downloading 42%');
  expect(installLabel('1.4.0', 100)).toBe('Installing…');
});
