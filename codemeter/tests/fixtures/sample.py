def classify(x, items):
    # comment lines are not SLOC
    if x > 0 and x < 10:
        return "small"
    elif x >= 10:
        return "big"
    for i in items:
        while i > 0:
            i -= 1
    return "neg" if x < 0 else "zero"


def a():
    return b()


def b():
    return c()


def c():
    return 1


def _private():
    return a()


class Store:
    def save(self, x):
        return self.check(x)

    def check(self, x):
        return x
