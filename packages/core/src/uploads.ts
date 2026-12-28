import { presign as nativePresign, presignForm as nativePresignForm } from "@ferrimock/node";

export interface PresignOptions {
  /** The method that the URL is for: `PUT` unless this says another. */
  method?: string;
  /** How long it is good for: `15m` unless this says otherwise. With `0s` it is over. */
  expires?: string;
  /** The media type that the client has to send. */
  type?: string;
}

export interface PresignFormOptions {
  /** Where the file will be. `${filename}` in it is the name that it has. */
  key?: string;
  expires?: string;
  /** The largest file that is taken, such as `5MB`. */
  maxSize?: string | number;
  /** The media type, or how it starts, such as `image/*`. */
  type?: string;
}

/**
 * Sign a URL of a `serve("uploads", …)`, as the server that is mocked gives it to
 * a client that is to send or fetch a file.
 *
 * ```ts
 * http.post("/api/photos", ({ request }) => {
 *   const url = new URL("/files/me.png", request.url).href;
 *   return HttpResponse.json({ uploadUrl: presign(url, { type: "image/png" }) });
 * });
 * ```
 */
export const presign = (url: string, options: PresignOptions = {}): string =>
  nativePresign(url, options);

/** What `createPresignedPost` of the AWS SDK gives: a form that a page sends a file with. */
export const presignForm = (
  url: string,
  options: PresignFormOptions = {}
): { url: string; fields: Record<string, string> } => nativePresignForm(url, options);
