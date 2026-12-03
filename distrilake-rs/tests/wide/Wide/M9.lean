import Wide.Root
def m9 : Nat := root + 9
def fib9 : Nat -> Nat
  | 0 => 0
  | 1 => 1
  | n + 2 => fib9 n + fib9 (n + 1)
theorem t9 : fib9 22 = 17711 := by native_decide
