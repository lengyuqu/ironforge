import { defineParams } from '@sveltejs/kit/params';
import { match as isPeople } from './repositoryPeople.ts';
import { match as isReference } from './repositoryReference.ts';

export const params = defineParams({
  repositoryPeople: (value) => isPeople(value) ? value : undefined,
  repositoryReference: (value) => isReference(value) ? value : undefined,
});
