## interface

*notice this only indicate ideals, not the final delineation*

```rust

trait GPIOPin : Clone {

}

trait InitOperation<A> {

    // append an input pin, with pin name, properties, and attachment data for callback
    fn input(&mut self, pin: &str, bias: Option<Bias>, ..., attach: A) -> Result<>;

    // append an input pin, with pin name, properties, and attachment data for callback
    fn output(&mut self, pin: &str, drive: Option<Drive>, ..., attach: A) -> Result<>;
}

trait SetOperation<A> {
    type GPIOPin;

    // append an pin and its target value, with attachment data for callback
    fn put(&mut self, pin: GPIOPin, value: PinValue, attach: A) -> Result<>;
}

trait GetOperation<A> {
    type GPIOPin;

    // append an pin, with attachment data for callback
    fn put(&mut self, pin: GPIOPin, attach: A) -> Result<>;
}

trait GPIODevice {
    type GPIOPin;

    fn new_init_op<A>(&self) -> InitOperation<A>;

    fn new_get_op<A>(&self) -> GetOperation<A>;

    fn new_set_op<A>(&self) -> SetOperation<A>;


    // create all the pins from InitOperation. 
    // when each pin create success, invoke callback with result GPIOPin and corresponding attached data
    // then return GPIOGroup and a EventStream
    // notice the order of callback is not guaranteed
    fn create<A>(&self, op: InitOperation<A>, callback: FnMut(result: GPIOPin, attach: A)) -> Result<(GPIOGroup, EventStream)>
}

trait GPIOGroup {
    type GPIOPin;

    fn get(&self, pin: GPIOPin) -> Result<PinValue>;

    fn get_batch<A>(&self, op: GetOperation<A>, callback: FnMut(result: Result<PinValue>, attach: A)) -> Result;

    fn set(&self, pin: GPIOPin, value: GPIOPin) -> Result;

    fn set_batch<A>(&self, op: SetOperation<A>, callback: FnMut(result: Result, attach: A)) -> Result;
}

```