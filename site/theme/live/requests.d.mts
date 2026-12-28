import type { Request } from './engine';

export function parseRequests(text: string): Request[];
export function bodyOf(request: Request): string;
export function templateMock(template: string): string;
