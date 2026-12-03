import Wide.Root
def m15 : Nat := root + 15
def fib15 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib15 n + fib15 (n + 1)
theorem t15 : fib15 22 = 17711 := by native_decide
