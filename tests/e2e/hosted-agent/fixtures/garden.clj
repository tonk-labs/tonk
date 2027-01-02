; A small space with a home of its own, for the tests of a shown view.
(concept :garden/task :the garden.task/title :as text
  @description "An outstanding garden job")
(concept :garden/finish :the garden.task/finish :as {:task entity})

(induce {:when #{(_ :garden/finish! {:task ?task}) (?task :garden/task ?title)}
         :retract #{(?task :garden/task ?title)}})

(concept :garden-task-view/ui :the garden.task.title.view/ui :as {:html any})
(view/html (?this :garden-task-view/ui ?view)
  (?this :garden/task ?title)
  (?view = [:p ?title " " [:button {:onclick (:garden/finish! {:task ?this})} "Finish task"]]))

(assert (id:test-seedlings :garden/task "Water seedlings"))
(assert (id:test-compost :garden/task "Turn compost"))

(concept :space/home :the garden.space/home :as {:subject entity}
  @description "Garden home page")
(concept :replica/subject :the dialog.replica/subject :as entity)
(rule (deduce (?this :space/home {:subject ?subject}))
  (?this :replica/subject ?subject :in :session))
(concept :space-home-view/ui :the garden.space.home.view/ui :as {:html any})
(view/html (?this :space-home-view/ui ?view)
  (?this :space/home _)
  (?view = [:div
             [:h1 "Planting day"]
             [:a {:href "/id:test-seedlings@garden.task%2Ftitle"} "Task details"]
             [:tonk-display {:model :garden.task/title :view "ui"}]]))

(concept :name/referent :the db.name/referent :as entity)
(assert (id:tonk/space :name/referent :garden.space/home))
