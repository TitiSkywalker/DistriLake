import Wide.Root
def m2 : Nat := root + 2
def fib2 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib2 n + fib2 (n + 1)
theorem t2 : fib2 22 = 17711 := by native_decide
