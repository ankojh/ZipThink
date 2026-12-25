/**
 * The pages of a list, following `next_cursor` for at most `maxPages` pages. The
 * cursor is opaque: pass it back as it came.
 */
export async function* pages<P extends { next_cursor: string | null }>(
  read: (cursor?: string) => Promise<P>,
  maxPages: number,
): AsyncGenerator<P, void, undefined> {
  let cursor: string | undefined;
  for (let count = 0; count < maxPages; count += 1) {
    const page = await read(cursor);
    yield page;
    if (page.next_cursor === null) return;
    cursor = page.next_cursor;
  }
}

/** A key for one submission. Keep it, and send it again only for that submission. */
export const newIdempotencyKey = (): string => crypto.randomUUID();
