import type { Request } from './engine';
import type { Files } from './useExample';

/** What a link has in it: the mocks as they are, and the request beside them. */
export interface Shared {
  files: Files;
  request: Request;
}

const through = async (bytes: Uint8Array, stream: GenericTransformStream) =>
  new Uint8Array(
    await new Response(
      new Blob([bytes as BlobPart]).stream().pipeThrough(stream),
    ).arrayBuffer(),
  );

export async function packed(shared: Shared): Promise<string> {
  const text = new TextEncoder().encode(JSON.stringify(shared));
  const small = await through(text, new CompressionStream('deflate-raw'));
  return btoa(String.fromCharCode(...small))
    .replace(/\+/g, '-')
    .replace(/\//g, '_')
    .replace(/=/g, '');
}

export async function unpacked(text: string): Promise<Shared> {
  const coded = atob(text.replace(/-/g, '+').replace(/_/g, '/'));
  const small = Uint8Array.from(coded, (letter) => letter.charCodeAt(0));
  const bytes = await through(small, new DecompressionStream('deflate-raw'));
  const { files, request } = JSON.parse(new TextDecoder().decode(bytes));
  if (typeof files !== 'object' || typeof request?.path !== 'string') {
    throw new Error('not a link of the playground');
  }
  return { files, request };
}
