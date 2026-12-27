import xin

made = []
for name in ["a", "b"]:

    def bound(name=name):
        return lambda: name  # the parameter around it

    def its_own():
        name = "c"
        return name

    def nested():
        def name():
            return 1

        return name()

    made += [bound, its_own, nested, lambda: [name for name in "xy"], lambda: [f(name) for name in "xy" for f in [str]]]
xin.literal("t", "".join(str(f()) for f in made[1:3]), export=True)
