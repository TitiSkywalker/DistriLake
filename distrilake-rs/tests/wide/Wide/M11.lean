import Wide.Root
def m11 : Nat := root + 11
def fib11 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib11 n + fib11 (n + 1)
theorem t11 : fib11 22 = 17711 := by native_decide
