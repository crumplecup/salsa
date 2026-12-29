# Cycles

## Claims

A thread that computes a query first claims it, so that no two compute it at once. A claim is one word for each key, naming the
thread that has it. A thread's number is also its age: the smaller number is the elder.

A thread that finds a key claimed does one of two things:

* If it is the elder and the owner is waiting, it **takes** the claim, and the claims the owner took after it. The owner is told
  when it wakes, drops what it had computed with them, and asks again.
* Otherwise it **waits** for the owner to give the claim up. Before it waits it **gives** to any elder that is waiting for one of
  its own claims that claim, and the ones it took after it.

So an elder never waits for a thread that is waiting, and no circle of waiting threads can form. Nothing has to look for one.

## Cycle detection

A cycle is a read of a key that is on the reading thread's own path: one it has claimed and not finished with. A cycle that runs
through several threads comes to be on one thread's path, because an elder takes the claims of a waiting younger one. That thread
then invokes the tracked function's configured cycle strategy, as for a cycle that no other thread was ever part of.

The members of a cycle keep their claims until the head of the cycle is done, so no other thread computes one of them meanwhile.

