export function match(param: string): param is 'stars' | 'watchers' {
  return param === 'stars' || param === 'watchers';
}
