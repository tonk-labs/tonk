(concept :remote-demo/ui :the xyz.test.remote-demo/ui :as {:html any})

(view/html (?this :remote-demo/ui ?view)
  (?this :remote-demo/title ?title)
  (?view = [:p {:class "remote-copy"} ?title]))
