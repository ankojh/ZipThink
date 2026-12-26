// What goes into a draft: attached text files, and the sample build failure.

export const MAX_ATTACHMENT_BYTES = 512 * 1024;
export const MAX_ATTACHMENTS = 5;

export interface Attachment {
  name: string;
  text: string;
  bytes: number;
}

/**
 * The files as text, checked here so that nothing unreadable or too large is
 * ever sent. `held` is what the draft already has. Throws with the file and why.
 */
export async function readFiles(files: File[], held: Attachment[]): Promise<Attachment[]> {
  if (held.length + files.length > MAX_ATTACHMENTS) {
    throw new Error(`At most ${MAX_ATTACHMENTS} files can be attached.`);
  }
  // Sizes are known without reading, so an oversized file is never loaded.
  let total = held.reduce((sum, file) => sum + file.bytes, 0);
  for (const file of files) {
    total += file.size;
    if (total > MAX_ATTACHMENT_BYTES) {
      throw new Error(`${file.name} is too large: attachments are limited to 512 KiB together.`);
    }
  }
  const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
  const read: Attachment[] = [];
  for (const file of files) {
    let text: string;
    try {
      text = decoder.decode(await file.arrayBuffer());
    } catch {
      throw new Error(`${file.name} is not UTF-8 text.`);
    }
    if (text.includes("\0")) throw new Error(`${file.name} is binary, not text.`);
    read.push({ name: file.name, text, bytes: file.size });
  }
  return read;
}

export const SAMPLE_TEXT =
  "Do not edit any files. Explain why CI failed. Tell me if the fix is confirmed.";

/** The synthetic CI-01 log: one real error among 10,000 repeated warnings. */
export function sampleLog(): Attachment {
  const warnings = (count: number) => Array<string>(count).fill("WARN retrying source map lookup");
  const lines = [
    "$ npm test",
    ...warnings(79),
    "config/test.ts:17:9",
    "Error: API_BASE_URL is unset",
    "Process exited with code 1",
    ...warnings(9921),
  ];
  const text = `${lines.join("\n")}\n`;
  return { name: "ci-01.log", text, bytes: text.length };
}
