"""The web form team's expectations of the refund queue (read by Geometer's
rule pipeline as state candidates; run against a desk database by the form's
own test suite, which is not part of this fixture).

`status` is expected to be one of the states the form knows. The worker also
writes `duplicate` when the chat agent refunded the request first: whether that
is a bug in the worker or a gap in this test is a question for review, which is
why a rule lifted from here stays a candidate until reviewed."""


def check_jobs(rows):
    for job in rows:
        assert job["status"] in ("queued", "claimed", "done", "failed")
        assert job["order_id"] is not None
