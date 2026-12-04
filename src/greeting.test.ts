import test from 'node:test';
import assert from 'node:assert/strict';
import { getWebGreeting } from './greeting';

test('web greeting returns Hello World', () => {
  assert.equal(getWebGreeting(), 'Hello World');
});
