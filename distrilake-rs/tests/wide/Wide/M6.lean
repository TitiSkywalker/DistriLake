import Wide.Root
def m6 : Nat := root + 6
def fib6 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib6 n + fib6 (n + 1)
theorem t6 : fib6 22 = 17711 := by native_decide
