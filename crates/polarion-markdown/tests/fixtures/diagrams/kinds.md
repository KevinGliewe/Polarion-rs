Diagrams of every configured language, mermaid built in:

```mermaid
graph TD
    A-->B
```

```d2
direction: right
a -> b: "x < y & z"
```

> A quoted one:
> 
> ```dot
> digraph { a -> b }
> ```

- A PNG one in a list item:
  
  ```plantuml
  @startuml
  Alice -> Bob: hi
  @enduml
  ```

The same d2 diagram again:

```d2
direction: right
a -> b: "x < y & z"
```

A language no kind names stays code:

```python
print("not a diagram")
```
