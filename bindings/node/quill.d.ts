export type Value = null | boolean | number | bigint | string | Real;
export class Real {
  constructor(n: number);
  n: number;
}
export function real(n: number): Real;
export class QuillError extends Error {}
export interface Connection {
  execute(command: string, params?: Value[]): any[][] | number;
  executeMany(command: string, rows: Value[][]): number;
  anchor(): string;
  backup(to: string): void;
  close(): void;
}
export function connect(path: string, key: string, anchor?: string): Connection;
