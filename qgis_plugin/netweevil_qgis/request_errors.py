"""Messages for failed API requests. No QGIS imports: the tests load it alone."""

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
