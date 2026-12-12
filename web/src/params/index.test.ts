import { expect, it } from 'vitest';
import { params } from './index';

it.each([
  ['stars', 'repositoryPeople'],
  ['watchers', 'repositoryPeople'],
  ['branches', 'repositoryReference'],
  ['tags', 'repositoryReference'],
  ['issues', null],
])('matches %s only on the intended repository route', async (value, expected) => {
  for (const [name, matcher] of Object.entries(params)) {
    const result = await matcher['~standard'].validate(value);
    if (name === expected) {
      expect(result).toEqual({ value });
    } else {
      expect(result.issues).toBeDefined();
    }
  }
});
