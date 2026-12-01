export function match(param: string): param is 'branches' | 'tags' {
  return param === 'branches' || param === 'tags';
}
