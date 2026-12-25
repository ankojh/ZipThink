# Inspect four stages and the reason for each edit

Open a run from Sessions. Above its attempts are what happened, in words, and
four stages: the original request, the sent context, the validated decision and
the delivered answer. A retry is shown with its reason and its charge. A
rejected attempt's cost has its own line.

Content is read only when you press Show content, one page at a time. It needs
capture (`policy.privacy.capture_content`), a signed-in browser and, for each
page, the right to read it. Without capture you see reasons, counts, timing and
unknowns. Sizes are bytes, not provider tokens.

## Example

A CI log repeats one warning. Select "Repeated text replaced by a marker", then
Show content on the original request. The replaced copy and the copy it points
to are marked. A place that redaction moved is said to be impossible to locate,
and nothing is marked for it.

`serve` today sends requests as they came and judges no answer, so a live run
reads "Sent as it came" and "Not made". A run made before this record existed
reads "not recorded".

## The routes

`GET /zipthink/v1/traces/{id}` has `changes`: codes, sizes and positions, never
content. It is `null` when nothing was recorded.

`GET /zipthink/v1/traces/{id}/content?stage=request|sent|decision|response&cursor=`
returns `{version, text, ranges, unlocated, next_cursor, expires_at_unix_ms}`.
`ranges` are UTF-8 bytes of `text`. It answers only the signed-in browser, with
`Cache-Control: private, no-store`.

## When it fails

Every refusal of content is the same `404 not_found`: deleted, expired, never
captured, no right, or a cursor that is wrong or from before a restart. The page
then drops what it held and says the content is unavailable. The record and the
timeline stay. Content captured before this version has no browser right and is
unavailable too.
