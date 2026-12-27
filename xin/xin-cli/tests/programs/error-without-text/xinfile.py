import xin


class Odd(Exception):
    def __str__(self):
        return self.missing


def check(sample):
    raise Odd("x")


check("s1")
