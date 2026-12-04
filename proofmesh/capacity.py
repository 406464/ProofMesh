"""A capacity limit that can change while callers hold slots."""

from threading import Condition


class Capacity:
    def __init__(self, limit):
        self._condition = Condition()
        self._active = 0
        self.limit = limit

    def resize(self, limit):
        if type(limit) is not int or limit < 1:
            raise ValueError("capacity must be a positive integer")
        with self._condition:
            self.limit = limit
            self._condition.notify_all()

    @property
    def active(self):
        with self._condition:
            return self._active

    def acquire(self, blocking=True, *, minimum_limit=0):
        with self._condition:
            if blocking:
                self._condition.wait_for(lambda: self._active < self.limit)
            elif self._active >= max(self.limit, minimum_limit):
                return False
            self._active += 1
            return True

    def release(self):
        with self._condition:
            if self._active == 0:
                raise ValueError("no active slot")
            self._active -= 1
            self._condition.notify()

    def __enter__(self):
        self.acquire()

    def __exit__(self, *exc):
        self.release()
