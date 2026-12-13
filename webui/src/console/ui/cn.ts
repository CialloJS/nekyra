import { clsx, type ClassValue } from 'clsx'

/**
 * 拼类名。
 *
 * 只用 clsx，不引 tailwind-merge：控制台的组件都是自己写的，
 * 变体之间不会出现「同一个属性两套类名打架」的情况，
 * 少一个依赖就少一份体积。
 */
export function cn(...inputs: ClassValue[]): string {
  return clsx(inputs)
}
