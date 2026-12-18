"""Messages for failed API requests. No QGIS imports: the tests load it alone."""

import json
import socket


def is_timeout(exc):
    """Whether `exc` is a request that got no answer in time.

    A read timeout comes as `socket.timeout`, which is `TimeoutError` from
    Python 3.10 and a class of its own before. A connect timeout comes as a
    `URLError` whose `reason` is one of them.
    """
    kinds = (socket.timeout, TimeoutError)
    return isinstance(exc, kinds) or isinstance(getattr(exc, "reason", None), kinds)


def request_error_message(exc, timeout_seconds):
    """The alert text for a request that failed with `exc`."""
    if is_timeout(exc):
        return (
            "API request failed: no answer within {:g} seconds. Increase "
            "'Timeout seconds' in the Settings tab and run it again."
        ).format(timeout_seconds)
    return "API request failed: {}".format(exc)


def http_error_message(body, fallback):
    """The message of an API error answer.

    `body` is the text of the answer. The API sends `{"error": "..."}`, with
    `diagnostics` for some analyses. `fallback` is used for an empty body.
    """
    try:
        parsed = json.loads(body)
        message = parsed.get("error") or body
        detail_lines = []
        for diagnostic in parsed.get("diagnostics") or []:
            detail_lines.append(
                "{}: {}".format(
                    diagnostic.get("code", "diagnostic"),
                    diagnostic.get("message", ""),
                ).strip()
            )
            for action in diagnostic.get("suggested_actions") or []:
                detail_lines.append("next: {}".format(action))
        if detail_lines:
            message = "{}\n{}".format(message, "\n".join(detail_lines))
        return message
    except Exception:
        return body or fallback
