export const EXAMPLES: {
  slug: string;
  group: string;
  name: string;
  about: string;
  /** The file to show first, if not the mocks. */
  opens?: string;
  files: Record<string, string>;
  requests: string;
}[];
