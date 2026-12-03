import Wide.Root
def m1 : Nat := root + 1
def fib1 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib1 n + fib1 (n + 1)
theorem t1 : fib1 22 = 17711 := by native_decide
