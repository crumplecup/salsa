# Type Safety Patterns

## Explicit Standards

* Name implicit program invariants and safety guarantees as unit structs or ZSTs.
* Called tokens, ZSTs, guarantees, markers, sidecars, proofs may be docked to values using newtype wrappers with phantom data fields.
* Value types without accompanying proofs are a red flag.
* ZSTs can express invariants, variants, phases, steps or states, depending on the semantic needs of the context.

## Validity Through Construction

* For a given ZST proof, the only way to obtain the token is through the canonical constructor, which validates on production, so any value with the accompanying proof token does not need to revalidate. It is cheaper to look at the proof tag than revalidate.
* Since the only way to obtain the token is through the constructor, no token is ever invalid or forged.
* Controlling creation through a constructor is also how you convince the compiler no funny business is occurring, as well as formal verification engines like Kani.

## Compose guarantees

* Once a value obtains a proof, either pass the proof along to the caller or aggregate it into a more complex proof.
  * E.g. A valid point might require X, Y, or X, Y, Z, ValidCrs token, and ValidVd token. The constructor produces a ValidPoint token that proves both ValidCrs and ValidVd, because you can't get a ValidPoint without providing them.
* We call the passing along or aggregation of proof tokens Exchanges.
  * Exchange because you should always give at least one token and get at least one token in exchange, or you are dropping your proofs.

## Enumerate Valid Program States as a Machine

* Enumerate all the valid states the program can be in.
  * Invalid states should not be possible to represent within the type semantics.
* Define transitions between valid states as exchanges.
  * Every transition should pass along the accumulated guarantees for later use.
  * User-facing API should expose the accumulated guarantees to the caller, so  our users don't have to redo our hard work revalidating.

## Antipatterns

* Erasure
  * Issue: The use of object safe type erasure as we encounter it in existing code bases restrict us to an interface without proof exchanges. We reach for proof tokens to discriminate, so by definition they are heterogeneous, and would necessitate a type object within a trait, precluding the use of dynamic dispatch. In cases where dynamic dispatch is the point, the entire abstraction needs a redesign.
  * Remedy: Use generics and monomorphize over value and token combinations.
* Unsafe
  * Issue: Unsafe specifies guarantees that the compiler cannot evaluate for us. In the type safety pattern, we use the compiler to double-check our work, so hiding stuff from the compiler is a no-no. You can also think of this as keeping implicit invariants, whereas in type safe designs we want explicit guarantees.
  * Remedy: Unsafe use encompasses many use cases, but here are a few general strategies for removing unsafe code.
    * Represent each invariant from the safety comment as a token type.
    * Take a step back and look at the broader code context. Where could these guarantee types come from? How can we provide them?
    * If the design blocker is further down the call stack, fix the foundation before doing the upper floor. Safe code further down the stack makes unsafe code unnecessary through careful provision of guarantees.
* Single Token Mindset
  * Issue: Conflating roles and responsibilities within a token.
  * Remedy: Use multiple tokens to enumerate the full range of guarantees and enforce separation of concerns between token roles.
    * ZSTs can express invariants, variants, phases, steps or states, depending on the semantic needs of the context. Name as many tokens as you have invariants. Trying to make one token do everything is a recipe for disaster.
* Locks
  * Mutex, OnceLock, etc.
* Interior mutability
  * RefCell, thread-local, etc.
  * Issue: Conceptually the same as unsafe, the purpose of a cell or thread-local mutable static is to hide from the compiler changes in state. In type safety, this robs us of the ability to leverage the compiler's reasoning ability to double-check our work. It's like hiding symptoms from your doctor, do you really want to do that? Developers defer to interior mutability when a single value type changes state without changing type, and this is the same kind of conflation as in lock semantics.
  * Remedy: Separate value semantics from operational semantics. For example, the value may stay a color, but for the stoplight state machine the transitions must only be green -> orange -> red -> green. Each color can be an enum variant with a single value type, but each state is a different type from the perspective of operational semantics. Enumerate the different semantic layers and use explicit tokens for each invariant until all your bases are covered.
* Panicking API
* Typestate as Fields
  * Issue: Optional fields and enum variants may be using sized data to represent typestate instead of ZSTs.
  * Remedy: Remove the option or enum field by separating presence/absence or variant type into different type states using the newtype wrapper pattern. Retain the original value semantics by unifying the separate state types using traits.
  * Example: Adult may or may not have a Child, so the developer uses Adult { child: Option<Child> }. These are two similar but different types masquerading as field data. The typesafe alternative is Adult {} | Parent { child: Child }.
    * Adult has no check for children.
    * Access to the child field is infallible for the Parent.

## Tips and Tricks

### Homogenization

* Issue: A single value type goes through several state transitions, while needing to perform operations over the value.
* Remedy: Newtype wrappers around the value, carrying the proof token as phantom data. Define exchanges using a trait interface where the proof token is a trait object, achieving monomorphized dispatch over value by state. Note that the homogenization pattern comes from implementing the trait over a series of newtypes, turning a value into a linear type of sorts, and that we include the proof token as phantom data for general type safety, as every exchange passes or exchanges these ZST tokens.

### Operational Semantics

* Example: For our Guard type, we have two valid states, on duty and off. To be on duty, the Guard must obtain an Armed token by presenting their firearm to the supervisor for inspection, and while on duty the Guard must renew their Awake token to ensure they are not sleeping on the job. To be off duty, the Guard must obtain a Disarmed token by checking their firearm into its locker and signing off with the supervisor. While off duty, the Guard does not need an Awake token. If we put these fields in a struct, i.e. Guard { on_duty: bool, armed: bool, awake: bool }, then this struct can get into invalid states. We can have a Guard that is on duty but not armed or awake, and the compiler will not even issue a warning.
  Let's start with a simpler Guard, just Guard {}, and start wrapping our humble unit struct in wrappers that represent state.
  * Armed(Guard): An Armed(Guard) is armed, and a Guard is not armed.
  * Awake(Armed(Guard)): An Awake(Armed(Guard)) is a Guard that is both armed an awake. An Armed(Guard) is armed but not awake.
  * Now we can express the necessary conditions for the guard's functions as type bounds.
    * fn<G: Awake(Armed(Guard))> on_duty(guard: G) -> SafePrison
    * fn<G: Guard> off_duty(guard: G) -> LivingForTheWeekend
    * Invalid states are unrepresentable, and the compiler will warn you if the guard is sleeping on duty.
    * Awake(Armed(Guard)) is a ZST and Guard { on_duty: bool, armed: bool, awake: bool } takes up space.

### Lock Semantics

* Issue: Developers perceive a need for a mutex for thread safety, or some other classic locking problem. This is a single token mindset, as the problem is that the operational semantics are different than the value semantics. Locking problems express ordering semantics between competing processes, whereas value semantics express the valid transformations one can perform over the value through different methods. It's the difference between what you are allowed to do to the type, vs. who is allowed to do it. Conflating the two by treating the value as homogeneous across states and wrapping it in a mutex is using a Single Token Mindset.
* Remedy: Model each orthogonal process as a self-contained state machine.
  * Discriminate between value and operational semantics by enumerating the different guarantees needed for each process in separate lists.
  * Define the valid states for each separate process so that each state machine is independent and closed.
  * Define the transitions between states as exchanges.
* It is like right-of-way in foil fencing, as opposed to epee or saber. In foil, you must have the right-of-way to strike your opponent, like turning left in a car. You obtain the right of way by following clear rules that are the same between both fencers.

### Watershed Pattern

> When it rains, water flows from headwaters to tributaries to main stems to the sea. In Rust, you hear a lot of talk about lazy evaluation, and async is lazy in the sense that it waits for you to poll it before doing anything. But what we are doing with memos is more like standing at the mouth where the main stem meets the sea. We have asked our questions like rain falling on the code, and in our recursive investigation, our water is carving routes through the landscape. When water is ready to return, it flows down, and we wait to receive it. This is not lazy evaluation, it is eager. And in the case of our memos, I think that is the missing dynamic for your total lookup. If the required information bubbled up actively, then the total lookup would occur like a spring bursting forth with new waters.

### Tower Analogy

Type safe programs are like building a tower, where each floor is made up of program states, and the transitions between floors are made up of token exchanges. The lower floors have no use for the proofs they produce, but pass them along anyway, exposing them in their methods to the floor above. The floors above require these proofs to drive exchanges of their own, and in turn must provide sufficient proofs to the floor above. When you omit the proof token, by passing a plain value, or dropping a token after getting it instead of passing it along, you are making it impossible to keep building the tower, because you are breaking the type safety chain, built from states where each transition is an exchange.

Breaking changes to the API are good when they add guarantees, more proofs allow us to build more onto our tower. Breaking changes are bad when they diminish guarantees, dropping proofs or watering them down.
