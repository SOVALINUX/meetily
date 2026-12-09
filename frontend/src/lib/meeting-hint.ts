/** Hover text for a meeting: when it was recorded and its auto-generated (original) title. */
export function formatMeetingHint(createdAt?: string, originalTitle?: string): string | undefined {
  const lines: string[] = [];
  if (originalTitle) lines.push(`Original title: ${originalTitle}`);
  if (createdAt) {
    const date = new Date(createdAt);
    if (!Number.isNaN(date.getTime())) {
      lines.push(`Date: ${date.toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' })}`);
    }
  }
  return lines.length ? lines.join('\n') : undefined;
}
