import Wide.Root
def m14 : Nat := root + 14
def fib14 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib14 n + fib14 (n + 1)
theorem t14 : fib14 22 = 17711 := by native_decide
